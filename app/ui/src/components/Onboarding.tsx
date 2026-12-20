// First-run onboarding: six short screens, every one skippable, none of
// them blocking on background work (browser heartbeat, media-tool
// downloads). All state shown here is real backend state, polled while
// the dialog is open and labelled honestly when it is stale or
// unavailable — registration on disk is never presented as a verified
// extension connection, and a queued tool is never presented as ready.
//
// Privacy defaults: on a genuine first run (ui_onboarded not yet set)
// clipboard watching and native notifications start OFF unless the user
// already chose otherwise — the store's unset-means-on default is
// corrected once, here, through the same persisted settings the
// Permissions screen toggles. Replaying onboarding from Settings never
// resets an existing choice.
import * as Switch from "@radix-ui/react-switch";
import { invoke } from "@tauri-apps/api/core";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";
import { useStore } from "../lib/store";
import { errText, getTransport } from "../lib/transport";
import type { BrowserStatus, ComponentInfo } from "../lib/types";
import { Button } from "./Button";
import { LogoMark } from "./Logo";
import {
  BrowserIcon, CheckIcon, DownloadIcon, FilmIcon, FolderIcon,
  GaugeIcon, GlobeIcon, RetryIcon,
} from "./icons";

const STEPS = [
  "Welcome",
  "Download folder",
  "Browser extension",
  "Media tools",
  "Permissions",
  "Finish",
] as const;
const TOTAL_STEPS = STEPS.length;
/* P6: short visible labels under each progress segment (full names stay in
   the step count + aria labels). */
const STEP_SHORT_LABELS = ["Welcome", "Folder", "Browser", "Media", "Permissions", "Finish"] as const;

type BrowserKey =
  | "chrome" | "firefox" | "firefox_flatpak" | "firefox_snap"
  | "chrome_flatpak" | "brave" | "vivaldi" | "edge" | "opera" | "chromium";

const BROWSERS: { key: BrowserKey; name: string; linuxOnly?: boolean }[] = [
  { key: "chrome", name: "Google Chrome" },
  { key: "firefox", name: "Mozilla Firefox" },
  { key: "brave", name: "Brave" },
  { key: "edge", name: "Microsoft Edge" },
  { key: "opera", name: "Opera" },
  { key: "vivaldi", name: "Vivaldi" },
  { key: "chromium", name: "Chromium" },
  { key: "firefox_flatpak", name: "Firefox Flatpak", linuxOnly: true },
  { key: "firefox_snap", name: "Firefox Snap", linuxOnly: true },
  { key: "chrome_flatpak", name: "Chrome Flatpak", linuxOnly: true },
];

const EXTENSION_PAGES: Record<string, string> = {
  chrome: "chrome://extensions", brave: "brave://extensions",
  edge: "edge://extensions", opera: "opera://extensions",
  vivaldi: "vivaldi://extensions", chromium: "chrome://extensions",
  firefox: "about:debugging",
};

const MEDIA_TOOLS: { name: string; label: string; purpose: string }[] = [
  { name: "yt-dlp", label: "yt-dlp", purpose: "Reads media pages and lists the formats you can download." },
  { name: "ffmpeg", label: "FFmpeg", purpose: "Merges separate video and audio streams into one file." },
  { name: "deno", label: "Deno", purpose: "Runs the small scripts some media sites require." },
];

const extAge = (secs: number) =>
  secs < 60 ? `${secs}s ago` : secs < 3600 ? `${Math.round(secs / 60)}m ago` : `${Math.round(secs / 3600)}h ago`;

function identityKey(key: BrowserKey): string {
  return key.startsWith("firefox") ? "firefox" : key.startsWith("chrome") ? "chrome" : key;
}

export function Onboarding() {
  const open = useStore((s) => s.onboardingOpen);
  const finish = useStore((s) => s.finishOnboarding);
  const setView = useStore((s) => s.setView);
  const openAdd = useStore((s) => s.openAdd);
  const clipboardUrl = useStore((s) => s.clipboardUrl);
  const settings = useStore((s) => s.settings);
  const settingsStatus = useStore((s) => s.settingsStatus);
  const updateSettings = useStore((s) => s.updateSettings);
  const categories = useStore((s) => s.categories);
  const listsStatus = useStore((s) => s.listsStatus);
  const refreshLists = useStore((s) => s.refreshLists);
  const clipboardWatch = useStore((s) => s.clipboardWatch);
  const setClipboardWatch = useStore((s) => s.setClipboardWatch);
  const notifications = useStore((s) => s.notifications);
  const setNotifications = useStore((s) => s.setNotifications);
  const privacyBusy = useStore((s) => s.privacyPreferencesBusy);
  const refreshPrivacy = useStore((s) => s.refreshPrivacyPreferences);
  const autostart = useStore((s) => s.autostart);
  const autostartBusy = useStore((s) => s.autostartBusy);
  const setAutostart = useStore((s) => s.setAutostart);
  const refreshAutostart = useStore((s) => s.refreshAutostart);
  const { t } = useTranslation();

  const [step, setStep] = useState(0);
  const [browserStatus, setBrowserStatus] = useState<BrowserStatus | null>(null);
  const [browserError, setBrowserError] = useState<string | null>(null);
  const [browserLoading, setBrowserLoading] = useState(false);
  const [repairBusy, setRepairBusy] = useState(false);
  // Inline install guidance: toasts render behind the onboarding overlay.
  const [installNotice, setInstallNotice] = useState<string | null>(null);
  const [mediaTools, setMediaTools] = useState<ComponentInfo[] | null>(null);
  const [mediaError, setMediaError] = useState<string | null>(null);
  const [mediaRetryBusy, setMediaRetryBusy] = useState<string | null>(null);
  const [newCatName, setNewCatName] = useState("");
  const [catBusy, setCatBusy] = useState(false);
  const [folderBusy, setFolderBusy] = useState(false);
  // Until the first-run privacy-default check settles, permission
  // toggles stay disabled so a tap cannot race the correction.
  const [permInitDone, setPermInitDone] = useState(false);

  const cardRef = useRef<HTMLDivElement>(null);
  const headingRef = useRef<HTMLHeadingElement>(null);
  const wasOpen = useRef(false);
  const browserSeq = useRef(0);
  const mediaSeq = useRef(0);

  // Fresh start each time the dialog opens (first run or Settings replay).
  useEffect(() => {
    if (open && !wasOpen.current) {
      setStep(0);
      setPermInitDone(false);
    }
    wasOpen.current = open;
  }, [open]);

  // Move focus to the new screen's heading so keyboard and screen-reader
  // users land on the content, not on a stale footer button.
  useEffect(() => {
    if (open) headingRef.current?.focus();
  }, [open, step]);

  // Privacy-safe first-run defaults (see header comment). Sequential
  // because the store serializes privacy-preference writes.
  useEffect(() => {
    if (!open) return;
    let alive = true;
    void (async () => {
      try {
        const ui = await getTransport().getUiSettings();
        if (ui["ui_onboarded"] !== "1") {
          if (ui["ui_clipboard_watch"] === undefined) await setClipboardWatch(false);
          if (ui["ui_notifications"] === undefined) await setNotifications(false);
        }
      } catch {
        // Preference read/write failed: toggles below show the store's
        // actual (possibly unavailable) values instead of a guess.
      } finally {
        if (alive) setPermInitDone(true);
      }
    })();
    if (useStore.getState().autostart === null) {
      void refreshAutostart().catch(() => { /* row shows unavailable + retry */ });
    }
    return () => { alive = false; };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open]);

  const loadBrowsers = useCallback(async (silent: boolean) => {
    const seq = ++browserSeq.current;
    if (!silent) setBrowserLoading(true);
    try {
      const next = await Promise.race([
        getTransport().browserStatus(),
        new Promise<never>((_, reject) =>
          window.setTimeout(() => reject(new Error("Browser status is taking longer than expected.")), 6000)),
      ]);
      if (seq === browserSeq.current) { setBrowserStatus(next); setBrowserError(null); }
    } catch (e) {
      if (seq === browserSeq.current) setBrowserError(errText(e));
    } finally {
      if (seq === browserSeq.current && !silent) setBrowserLoading(false);
    }
  }, []);

  // Poll the extension heartbeat while open so "Connected" appears live
  // the moment the user opens the extension popup (MV3 backgrounds sleep
  // when idle, so a one-shot read would go stale immediately).
  useEffect(() => {
    if (!open) return;
    void loadBrowsers(false);
    const id = window.setInterval(() => void loadBrowsers(true), 4000);
    return () => { window.clearInterval(id); ++browserSeq.current; };
  }, [open, loadBrowsers]);

  const loadMedia = useCallback(async () => {
    const seq = ++mediaSeq.current;
    try {
      const res = await getTransport().command<{ items: ComponentInfo[] }>("components_list");
      if (seq !== mediaSeq.current) return;
      if (!res || !Array.isArray(res.items)) throw new Error("Component list was not returned");
      setMediaTools(res.items);
      setMediaError(null);
    } catch (e) {
      // Keep the last known list; label it stale instead of blanking it.
      if (seq === mediaSeq.current) setMediaError(errText(e));
    }
  }, []);

  // Media tools download in the background from first launch; poll their
  // real state for the whole dialog so the Finish summary is current.
  useEffect(() => {
    if (!open) return;
    void loadMedia();
    const id = window.setInterval(() => void loadMedia(), 2500);
    return () => { window.clearInterval(id); ++mediaSeq.current; };
  }, [open, loadMedia]);

  if (!open) return null;

  const ext = browserStatus?.extension;
  const visibleBrowsers = BROWSERS.filter(
    (b) => !b.linuxOnly || browserStatus?.platform === "linux",
  );
  const connectedBrowsers = visibleBrowsers.filter(
    (b) => ext?.browsers?.[identityKey(b.key)]?.connected,
  );
  const registeredBrowsers = visibleBrowsers.filter((b) => {
    const entry = browserStatus?.[b.key];
    return entry?.manifest && entry.detected !== false;
  });
  const mediaReady = MEDIA_TOOLS.filter((tool) => {
    const c = mediaTools?.find((item) => item.name === tool.name);
    return Boolean(c && (c.binary_path || c.system_path));
  }).length;

  // Stable summary for the polite live region: changes only on real
  // transitions, so polling never spams a screen reader.
  const liveSummary = [
    connectedBrowsers.length > 0
      ? `Extension connected in ${connectedBrowsers.map((b) => b.name).join(", ")}.`
      : "No browser extension connected yet.",
    mediaTools
      ? `Media tools ready: ${mediaReady} of ${MEDIA_TOOLS.length}.`
      : "Media tool status not available yet.",
  ].join(" ");

  const next = () => {
    if (step >= TOTAL_STEPS - 1) finish();
    else setStep(step + 1);
  };
  const back = () => setStep(Math.max(0, step - 1));

  const onKeyDown = (e: React.KeyboardEvent) => {
    if (e.key === "Escape") {
      e.preventDefault();
      finish();
      return;
    }
    if (e.key === "Enter") {
      // Enter advances only from non-interactive ground; buttons,
      // switches and inputs keep their native Enter behaviour.
      const target = e.target as HTMLElement;
      if (!target.closest("button, input, textarea, select, a[href], [role='switch']")) {
        e.preventDefault();
        next();
      }
      return;
    }
    if (e.key === "Tab" && cardRef.current) {
      // Keep focus inside the modal.
      const focusables = Array.from(
        cardRef.current.querySelectorAll<HTMLElement>(
          "button:not(:disabled), input:not(:disabled), [href], [tabindex]:not([tabindex='-1'])",
        ),
      ).filter((el) => el.offsetParent !== null);
      const first = focusables[0];
      const last = focusables[focusables.length - 1];
      if (!first || !last) return;
      if (e.shiftKey && document.activeElement === first) {
        e.preventDefault();
        last.focus();
      } else if (!e.shiftKey && document.activeElement === last) {
        e.preventDefault();
        first.focus();
      }
    }
  };

  const browseFolder = async () => {
    if (folderBusy) return;
    setFolderBusy(true);
    try {
      const picked = await openDialog({
        directory: true,
        multiple: false,
        defaultPath: settings?.default_save_path || undefined,
      });
      if (typeof picked === "string" && picked) {
        await updateSettings({ default_save_path: picked });
        toast.success("Download folder saved");
      }
    } catch (e) {
      toast.error("Could not save the download folder", { description: errText(e) });
    } finally {
      setFolderBusy(false);
    }
  };

  const addCategory = async () => {
    const name = newCatName.trim();
    if (!name || catBusy) return;
    setCatBusy(true);
    try {
      await getTransport().command("category_create", { name });
      setNewCatName("");
      await refreshLists();
    } catch (e) {
      toast.error("Could not add the category", { description: errText(e) });
    } finally {
      setCatBusy(false);
    }
  };

  const installFor = async (name: string, key: BrowserKey) => {
    const identity = identityKey(key);
    try {
      await invoke("reveal_extension_files");
    } catch (e) {
      setInstallNotice(`Could not show the extension files: ${errText(e)}`);
      return;
    }
    setInstallNotice(
      identity === "firefox"
        ? `Extension files for ${name} are shown in your file manager. Unzip the firefox file, then open about:debugging \u2192 This Firefox \u2192 Load Temporary Add-on and pick manifest.json. Then open the extension popup once \u2014 this screen updates live.`
        : `Extension files for ${name} are shown in your file manager. Unzip the chrome file, then open ${EXTENSION_PAGES[identity] ?? "chrome://extensions"}, turn on Developer mode, and choose Load unpacked. Then open the extension popup once \u2014 this screen updates live.`,
    );
  };

  const repair = async () => {
    if (repairBusy) return;
    setRepairBusy(true);
    try {
      const written = await getTransport().repairManifests();
      toast.message(
        written === 0
          ? "No completed manifest operations were reported"
          : `${written} browser registration${written === 1 ? "" : "s"} written`,
        { description: "Registration is on-disk setup only; the extension still needs to connect before downloads are caught." },
      );
      await loadBrowsers(false);
    } catch (e) {
      toast.error("Manifest repair could not be confirmed", {
        description: `Some changes may have been applied. Refresh before retrying. (${errText(e)})`,
      });
    } finally {
      setRepairBusy(false);
    }
  };

  const retryMedia = async (name: string, label: string) => {
    if (mediaRetryBusy) return;
    setMediaRetryBusy(name);
    try {
      await getTransport().command("components_install", { name });
      toast.success(`${label} download requested`, {
        description: "It continues in the background; you can keep going.",
      });
      await loadMedia();
    } catch (e) {
      toast.error(`Could not start the ${label} download`, { description: errText(e) });
    } finally {
      setMediaRetryBusy(null);
    }
  };

  const startFirstDownload = () => {
    finish();
    openAdd(clipboardUrl ?? undefined, { deferProbe: Boolean(clipboardUrl) });
  };

  const browserRow = (key: BrowserKey, name: string) => {
    const entry = browserStatus?.[key];
    const seen = ext?.browsers?.[identityKey(key)];
    const phantom = Boolean(entry?.manifest && entry.detected === false);
    const pill = !browserStatus
      ? (browserLoading ? "Checking…" : "Unavailable")
      : seen?.connected
        ? "Connected"
        : seen?.last_seen_secs != null
          ? `Seen ${extAge(seen.last_seen_secs)}`
          : entry?.detected === false
            ? "Not installed"
            : entry?.manifest
              ? "Registered"
              : entry
                ? "Not registered"
                : "Not reported";
    const desc = seen?.connected
      ? "Extension connected now. Eligible downloads will be offered to Getrix."
      : seen?.last_seen_secs != null
        ? `Extension last seen ${extAge(seen.last_seen_secs)}. Browsers sleep idle extensions — opening its popup reconnects it.`
        : entry?.detected === false
          ? phantom
            ? "Not detected on this computer. A registration file exists and applies automatically if the browser is installed later."
            : "Not detected on this computer."
          : entry?.manifest
            ? "Registered with Getrix. Install the extension, then open its popup once to connect."
            : entry
              ? "Detected, but no Getrix registration was found. Try Repair below, then install the extension."
              : "This browser was not reported by the backend.";
    return (
      <li key={key} className="ob-row">
        <span className="browser-icon" aria-hidden="true"><BrowserIcon browser={key} /></span>
        <span className="ob-row-text">
          <span className="ob-row-name">{name}</span>
          <span className="ob-row-desc">{desc}</span>
        </span>
        <span className={`status-pill ${seen?.connected ? "is-ok" : ""}`}>{pill}</span>
        {entry?.detected !== false ? (
          <Button size="sm" onClick={() => void installFor(name, key)}>
            {seen ? "Reinstall" : "Install extension"}
          </Button>
        ) : null}
      </li>
    );
  };

  const mediaRow = (tool: (typeof MEDIA_TOOLS)[number]) => {
    const c = mediaTools?.find((item) => item.name === tool.name);
    const ready = Boolean(c && (c.binary_path || c.system_path));
    const pill = !mediaTools
      ? (mediaError ? "Unavailable" : "Checking…")
      : !c
        ? "Not reported"
        : c.installing
          ? "Downloading…"
          : ready
            ? "Ready"
            : c.install_error
              ? "Waiting to retry"
              : "Queued";
    const desc = !mediaTools
      ? mediaError
        ? "Status could not be read. The background download is unaffected."
        : "Checking the background download…"
      : !c
        ? "The backend did not report this tool."
        : c.installing
          ? `${tool.purpose} Downloading in the background now.`
          : c.binary_path
            ? `${tool.purpose} Installed${c.version ? ` (version ${c.version})` : ""}.`
            : c.system_path
              ? `${tool.purpose} A system copy was found; its version was not checked.`
              : c.install_error
                ? `${tool.purpose} Last attempt failed (${c.install_error}). Getrix retries automatically — or retry now.`
                : `${tool.purpose} Queued for background download.`;
    return (
      <li key={tool.name} className="ob-row">
        <span className="ob-row-text">
          <span className="ob-row-name">{tool.label}</span>
          <span className="ob-row-desc">{desc}</span>
        </span>
        <span className={`status-pill ${ready ? "is-ok" : ""}`}>{pill}</span>
        {mediaTools && c && !ready && !c.installing ? (
          <Button
            size="sm"
            loading={mediaRetryBusy === tool.name}
            disabled={mediaRetryBusy !== null}
            onClick={() => void retryMedia(tool.name, tool.label)}
          >
            <RetryIcon width={16} height={16} /> Retry now
          </Button>
        ) : null}
      </li>
    );
  };

  const permissionRow = (
    label: string,
    desc: string,
    value: boolean | null,
    busy: boolean,
    onChange: (v: boolean) => void,
    onRetry: () => void,
  ) => (
    <li className="ob-row">
      <span className="ob-row-text">
        <span className="ob-row-name" id={`ob-perm-${label.replace(/\W+/g, "-")}`}>{label}</span>
        <span className="ob-row-desc">{desc}</span>
      </span>
      {value === null ? (
        <span className="ob-row-control">
          <span className="muted-note" role="status">{busy ? "Checking…" : "Unavailable"}</span>
          <Button size="sm" disabled={busy} onClick={onRetry}>Retry</Button>
        </span>
      ) : (
        <Switch.Root
          className="switch-root"
          checked={value}
          disabled={busy || !permInitDone}
          onCheckedChange={onChange}
          aria-label={label}
        >
          <Switch.Thumb className="switch-thumb" />
        </Switch.Root>
      )}
    </li>
  );

  const heading = [
    t("onboarding.welcome_title"),
    "Where downloads land",
    t("onboarding.browser_title"),
    "Media tools, handled for you",
    "Your call on permissions",
    t("onboarding.ready_title"),
  ][step];

  return (
    <div className="ob-overlay" onKeyDown={onKeyDown}>
      <div
        ref={cardRef}
        className="ob-card"
        role="dialog"
        aria-modal="true"
        aria-labelledby="ob-heading"
        aria-describedby="ob-step-count"
      >
        <div className="ob-chrome ob-chrome-top">
          <span className="ob-brand">
            <LogoMark size={20} />
            <span>Getrix setup</span>
          </span>
          <span id="ob-step-count" className="ob-step-count">
            Step {step + 1} of {TOTAL_STEPS} — {STEPS[step]}
          </span>
        </div>
        <div
          className="ob-progress"
          role="progressbar"
          aria-label="Setup progress"
          aria-valuemin={1}
          aria-valuemax={TOTAL_STEPS}
          aria-valuenow={step + 1}
          aria-valuetext={`Step ${step + 1} of ${TOTAL_STEPS}: ${STEPS[step]}`}
        >
          {STEPS.map((label, i) => (
            <button
              key={label}
              type="button"
              className={`ob-segment ${i < step ? "is-done" : i === step ? "is-current" : ""}`}
              aria-label={`Go to step ${i + 1}: ${label}`}
              aria-current={i === step ? "step" : undefined}
              onClick={() => setStep(i)}
            >
              <span className="ob-segment-label" aria-hidden="true">{STEP_SHORT_LABELS[i]}</span>
            </button>
          ))}
        </div>

        <div className="ob-body step-in" key={step}>
          <h2 id="ob-heading" ref={headingRef} tabIndex={-1} className="ob-title">
            {heading}
          </h2>

          {step === 0 ? (
            <>
              <p className="ob-text">
                A download manager built like an instrument: fast, resumable,
                and honest about what it is doing. No account needed —
                downloads and settings are managed locally on this computer.
                Setup takes a minute, and every screen can be skipped.
              </p>
              <ul className="ob-list">
                <li className="ob-row">
                  <GaugeIcon width={18} height={18} aria-hidden="true" />
                  <span className="ob-row-text">
                    <span className="ob-row-name">Parallel, resumable downloads</span>
                    <span className="ob-row-desc">Multiple connections per file where the server allows ranges, and supported downloads resume after interruptions.</span>
                  </span>
                </li>
                <li className="ob-row">
                  <GlobeIcon width={18} height={18} aria-hidden="true" />
                  <span className="ob-row-text">
                    <span className="ob-row-name">Browser capture</span>
                    <span className="ob-row-desc">The extension can hand eligible browser downloads to Getrix. You will see live connection status before you rely on it.</span>
                  </span>
                </li>
                <li className="ob-row">
                  <FilmIcon width={18} height={18} aria-hidden="true" />
                  <span className="ob-row-text">
                    <span className="ob-row-name">Media downloads</span>
                    <span className="ob-row-desc">Save video and audio from media pages. The tools for this download in the background — setup never waits for them.</span>
                  </span>
                </li>
              </ul>
            </>
          ) : step === 1 ? (
            <>
              <p className="ob-text">
                New downloads land in this folder unless a category sends them
                elsewhere. {t("onboarding.change_anytime")}
              </p>
              <div className="ob-folder">
                <FolderIcon width={18} height={18} aria-hidden="true" />
                {settings?.default_save_path ? (
                  <span className="ob-path mono">{settings.default_save_path}</span>
                ) : settingsStatus === "unavailable" ? (
                  <span className="ob-path" role="status">
                    The configured folder could not be read. You can still choose one.
                  </span>
                ) : (
                  <span aria-busy="true" aria-label="Loading default folder" className="ob-path">
                    <span className="skel" style={{ display: "block", height: 12, width: "70%" }} />
                  </span>
                )}
                <Button onClick={() => void browseFolder()} loading={folderBusy}>
                  {t("onboarding.browse_folder")}
                </Button>
              </div>

              <h3 className="ob-subtitle">Categories</h3>
              <p className="ob-text">
                Downloads are auto-assigned to a category by file type and land
                in a subfolder named after it. Add your own now or later in
                Settings → Downloads.
              </p>
              {listsStatus === "unavailable" ? (
                <p className="ob-text" role="alert">
                  Categories could not be read right now.{" "}
                  <Button size="sm" onClick={() => void refreshLists()}>Retry</Button>
                </p>
              ) : listsStatus === "loading" && categories.length === 0 ? (
                <p className="ob-text" role="status">Loading categories…</p>
              ) : categories.length === 0 ? (
                <p className="ob-text">No categories yet.</p>
              ) : (
                <ul className="ob-list">
                  {categories.map((c) => (
                    <li key={c.id} className="ob-row">
                      <span className="ob-row-text">
                        <span className="ob-row-name">{c.name}</span>
                        <span className="ob-row-desc mono ob-path-inline">
                          {c.save_path ?? `${settings?.default_save_path ?? "…"}/${c.name}`}
                        </span>
                      </span>
                    </li>
                  ))}
                </ul>
              )}
              <div className="ob-add-cat">
                <input
                  className="input"
                  aria-label="New category name"
                  placeholder="New category name"
                  value={newCatName}
                  disabled={catBusy}
                  onChange={(e) => setNewCatName(e.target.value)}
                  onKeyDown={(e) => { if (e.key === "Enter") void addCategory(); }}
                />
                <Button loading={catBusy} disabled={!newCatName.trim()} onClick={() => void addCategory()}>
                  Add category
                </Button>
              </div>
            </>
          ) : step === 2 ? (
            <>
              <p className="ob-text">
                Install the extension in a browser you use, then open its popup
                once. This screen watches for the extension's live heartbeat —
                “Connected” only appears when the extension actually answers.
                Skipping is fine; paste links with Ctrl+V any time.
              </p>
              {browserError ? (
                <p className="ob-text" role="alert">
                  Browser status is unavailable{browserStatus ? "; the list below may be out of date" : ""}: {browserError}{" "}
                  <Button size="sm" loading={browserLoading} onClick={() => void loadBrowsers(false)}>Retry</Button>
                </p>
              ) : null}
              {installNotice ? (
                <p className="ob-text" role="status">{installNotice}</p>
              ) : null}
              {ext && ext.connected && connectedBrowsers.length === 0 ? (
                <p className="ob-text" role="status">
                  An extension is connected, but it did not say which browser it
                  belongs to — update the extension for per-browser status.
                </p>
              ) : null}
              <ul className="ob-list">
                {visibleBrowsers.map((b) => browserRow(b.key, b.name))}
              </ul>
              <div className="ob-actions">
                <Button size="sm" loading={browserLoading} disabled={repairBusy} onClick={() => void loadBrowsers(false)}>
                  Refresh status
                </Button>
                <Button size="sm" loading={repairBusy} disabled={browserLoading} onClick={() => void repair()}>
                  {repairBusy ? "Repairing…" : "Repair registration"}
                </Button>
                <span className="ob-hint">
                  Repair rewrites Getrix's on-disk browser registrations. It does
                  not install an extension or verify a connection.
                </span>
              </div>
            </>
          ) : step === 3 ? (
            <>
              <p className="ob-text">
                Media downloads use yt-dlp, FFmpeg and Deno. They are not
                bundled: Getrix downloads them in the background from their
                publishers, checks each download against the publisher
                checksum, and keeps them updated. This never blocks setup —
                continue whenever you like.
              </p>
              {mediaError && mediaTools ? (
                <p className="ob-text" role="alert">
                  The latest status could not be read; showing the last known
                  state. The background download is unaffected.
                </p>
              ) : null}
              <ul className="ob-list">
                {MEDIA_TOOLS.map((tool) => mediaRow(tool))}
              </ul>
              <p className="ob-text" role="status">
                {mediaTools && mediaReady === MEDIA_TOOLS.length
                  ? "All media tools are ready."
                  : "Anything still downloading or waiting to retry finishes on its own in the background. Regular downloads work either way."}
              </p>
            </>
          ) : step === 4 ? (
            <>
              <p className="ob-text">
                Everything here is opt-in and starts off on a first run. Turn on
                only what you want — each choice is saved immediately and can be
                changed later in Settings.
              </p>
              <ul className="ob-list">
                {permissionRow(
                  "Native notifications",
                  "A system notification when a download finishes or fails. Off means notices stay inside the app window.",
                  notifications,
                  privacyBusy,
                  (v) => void setNotifications(v).catch((e) =>
                    toast.error("Could not confirm notification preference", { description: errText(e) })),
                  () => void refreshPrivacy().catch((e) =>
                    toast.error("Could not read preferences", { description: errText(e) })),
                )}
                {permissionRow(
                  "Start on login",
                  "Launch Getrix when you sign in, so browser capture and queued downloads are ready. The switch shows what the operating system reports.",
                  autostart,
                  autostartBusy,
                  (v) => void setAutostart(v).catch((e) =>
                    toast.error("Could not confirm login startup", { description: errText(e) })),
                  () => void refreshAutostart().catch((e) =>
                    toast.error("Could not check login startup", { description: errText(e) })),
                )}
                {permissionRow(
                  "Watch clipboard for links",
                  "When you copy a download link, Getrix offers to add it. The offer shows only the site origin, and nothing is downloaded until you confirm.",
                  clipboardWatch,
                  privacyBusy,
                  (v) => void setClipboardWatch(v).catch((e) =>
                    toast.error("Could not confirm clipboard preference", { description: errText(e) })),
                  () => void refreshPrivacy().catch((e) =>
                    toast.error("Could not read preferences", { description: errText(e) })),
                )}
              </ul>
            </>
          ) : (
            <>
              <p className="ob-text">{t("onboarding.ready_body")}</p>
              <ul className="ob-list">
                <li className="ob-row">
                  <FolderIcon width={18} height={18} aria-hidden="true" />
                  <span className="ob-row-text">
                    <span className="ob-row-name">Download folder</span>
                    <span className="ob-row-desc mono ob-path-inline">
                      {settings?.default_save_path ?? "Not read yet — check Settings → Downloads."}
                    </span>
                  </span>
                </li>
                <li className="ob-row">
                  <GlobeIcon width={18} height={18} aria-hidden="true" />
                  <span className="ob-row-text">
                    <span className="ob-row-name">Browser extension</span>
                    <span className="ob-row-desc">
                      {connectedBrowsers.length > 0
                        ? `Connected in ${connectedBrowsers.map((b) => b.name).join(", ")}.`
                        : registeredBrowsers.length > 0
                          ? `Registered for ${registeredBrowsers.map((b) => b.name).join(", ")}; open the extension popup once to connect. Finish anytime in Settings → Browsers.`
                          : "Not connected yet. Set it up anytime in Settings → Browsers."}
                    </span>
                  </span>
                  {connectedBrowsers.length === 0 ? (
                    <Button size="sm" onClick={() => { finish(); setView("settings", "browsers"); }}>
                      {t("onboarding.open_browser_settings")}
                    </Button>
                  ) : (
                    <span className="status-pill is-ok"><CheckIcon width={16} height={16} /> Connected</span>
                  )}
                </li>
                <li className="ob-row">
                  <FilmIcon width={18} height={18} aria-hidden="true" />
                  <span className="ob-row-text">
                    <span className="ob-row-name">Media tools</span>
                    <span className="ob-row-desc">
                      {mediaTools
                        ? mediaReady === MEDIA_TOOLS.length
                          ? "yt-dlp, FFmpeg and Deno are ready."
                          : `${mediaReady} of ${MEDIA_TOOLS.length} ready; the rest finish in the background.`
                        : "Status unavailable; background setup continues either way."}
                    </span>
                  </span>
                </li>
                <li className="ob-row">
                  <DownloadIcon width={18} height={18} aria-hidden="true" />
                  <span className="ob-row-text">
                    <span className="ob-row-name">Permissions</span>
                    <span className="ob-row-desc">
                      {[
                        `Notifications ${notifications === null ? "unavailable" : notifications ? "on" : "off"}`,
                        `start on login ${autostart === null ? "unavailable" : autostart ? "on" : "off"}`,
                        `clipboard watching ${clipboardWatch === null ? "unavailable" : clipboardWatch ? "on" : "off"}`,
                      ].join(" · ")}. Change anytime in Settings.
                    </span>
                  </span>
                </li>
              </ul>
              <div className="ob-actions ob-actions-center">
                <Button variant="primary" onClick={startFirstDownload}>
                  {clipboardUrl ? "Review the copied link" : t("onboarding.ready_cta")}
                </Button>
              </div>
            </>
          )}
        </div>

        <p className="ob-visually-hidden" role="status" aria-live="polite">{liveSummary}</p>

        <div className="ob-chrome ob-foot">
          {step < TOTAL_STEPS - 1 ? (
            <Button variant="ghost" onClick={finish} aria-label="Skip setup entirely and go to downloads">
              Skip setup
            </Button>
          ) : <span />}
          <span className="ob-foot-nav">
            {step > 0 ? (
              <Button variant="ghost" onClick={back}>{t("common.back")}</Button>
            ) : null}
            <Button variant="primary" onClick={next}>
              {step === TOTAL_STEPS - 1 ? t("common.finish") : t("common.next")}
            </Button>
          </span>
        </div>
      </div>
    </div>
  );
}
