import * as Select from "@radix-ui/react-select";
import * as Switch from "@radix-ui/react-switch";
import { invoke } from "@tauri-apps/api/core";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { createContext, useCallback, useContext, useEffect, useId, useRef, useState, type ReactNode } from "react";
import { toast } from "sonner";
import { useTranslation } from "react-i18next";
import { LANGUAGES } from "../i18n";
import { useStore } from "../lib/store";
import { errText, getTransport } from "../lib/transport";
import type { AppInfo, BrowserStatus, ComponentInfo, ComponentUpdate, DensityPref, ModePref, MotionPref, ThemePref } from "../lib/types";
import { Button } from "./Button";
import { WhenDoneSetting } from "./WhenDoneSetting";
import { ExperimentalOfflineExport } from "./ExperimentalOfflineExport";
import { ExperimentalSiteCapture } from "./ExperimentalSiteCapture";
import { ExperimentalFtp } from "./ExperimentalFtp";
import { BellIcon, BrowserIcon, CheckCircleIcon, ChevronDownIcon, CopyIcon, DownloadIcon, GlobeIcon, MagnetIcon, SearchIcon, SlidersIcon } from "./icons";

const SECTIONS = [
  { id: "general", label: "General", Icon: SlidersIcon },
  { id: "downloads", label: "Downloads", Icon: DownloadIcon },
  { id: "torrents", label: "Torrents", Icon: MagnetIcon },
  { id: "appearance", label: "Appearance", Icon: SlidersIcon },
  { id: "notifications", label: "Notifications", Icon: BellIcon },
  { id: "browsers", label: "Browsers", Icon: GlobeIcon },
  { id: "advanced", label: "Advanced", Icon: SlidersIcon },
  { id: "about", label: "About", Icon: CheckCircleIcon },
] as const;

type SectionId = (typeof SECTIONS)[number]["id"];

/* P4: cross-section settings search index. Labels must match the SetRow
   labels (or their `search` prop) so picking a result filters the target
   section down to that row; keywords catch synonyms users actually type. */
const SETTINGS_INDEX: Record<SectionId, { label: string; keywords?: string }[]> = {
  general: [
    { label: "Start on login", keywords: "autostart startup boot" },
    { label: "Watch clipboard for links", keywords: "clipboard copy paste url" },
    { label: "Auto-resume after restart", keywords: "resume interrupted restart" },
    { label: "On complete", keywords: "finished done notify" },
  ],
  downloads: [
    { label: "Default save folder", keywords: "directory path location browse" },
    { label: "Extract ZIP files automatically", keywords: "unzip archive extract" },
    { label: "Keep history", keywords: "retention days delete old" },
    { label: "Max parallel downloads", keywords: "concurrent simultaneous queue" },
    { label: "Default connections", keywords: "segments parallel threads" },
    { label: "When all downloads finish", keywords: "shutdown sleep close done" },
    { label: "Categories", keywords: "folders organise organize file type" },
    { label: "Global direct download limit", keywords: "speed bandwidth throttle cap rate" },
    { label: "Loopback API", keywords: "local api token cli" },
    { label: "Phone dashboard", keywords: "remote mobile qr status page" },
    { label: "Dashboard URL", keywords: "remote phone link token" },
    { label: "Proxies", keywords: "proxy socks http" },
    { label: "Component status", keywords: "yt-dlp ffmpeg deno media tools video" },
    { label: "Check for updates", keywords: "yt-dlp ffmpeg deno media tools component" },
  ],
  torrents: [
    { label: "Listening port", keywords: "torrent port inbound" },
    { label: "DHT", keywords: "torrent peers discovery" },
    { label: "Global download limit", keywords: "torrent speed bandwidth throttle" },
    { label: "Per-torrent upload and download limits", keywords: "torrent speed upload seed" },
  ],
  appearance: [
    { label: "Theme", keywords: "dark light system colour color appearance" },
    { label: "Interface mode", keywords: "simple advanced" },
    { label: "Motion", keywords: "animation reduced off transitions" },
    { label: "Language", keywords: "locale translation i18n" },
    { label: "Density", keywords: "compact comfortable row height" },
    { label: "Accent color", keywords: "accent colour color preset swatch amber blue green purple rose teal" },
  ],
  notifications: [
    { label: "Native notifications", keywords: "system alerts notify" },
    { label: "In-app toasts", keywords: "toast popup notices" },
    { label: "Completion sound", keywords: "audio chime beep" },
  ],
  browsers: [
    { label: "Google Chrome", keywords: "browser extension" },
    { label: "Mozilla Firefox", keywords: "browser extension" },
    { label: "Brave", keywords: "browser extension" },
    { label: "Vivaldi", keywords: "browser extension" },
    { label: "Microsoft Edge", keywords: "browser extension" },
    { label: "Opera", keywords: "browser extension" },
    { label: "Chromium", keywords: "browser extension" },
    { label: "Native bridge", keywords: "native messaging host extension" },
    { label: "Extension connection", keywords: "heartbeat connected browser" },
    { label: "Manifest status", keywords: "native messaging registration" },
    { label: "Repair browser integration", keywords: "fix manifests register" },
    { label: "Safari", keywords: "browser extension apple" },
    { label: "Install extension", keywords: "browser addon load unpacked" },
  ],
  advanced: [
    { label: "Keyboard shortcuts", keywords: "hotkeys keys palette" },
    { label: "Developer options", keywords: "debug technical paths errors" },
    { label: "Data folder", keywords: "database logs location path" },
    { label: "Database", keywords: "sqlite backup restore" },
    { label: "Safe mode", keywords: "troubleshooting recovery startup" },
    { label: "Setup guide", keywords: "onboarding welcome wizard rerun" },
    { label: "FTP retrieval", keywords: "ftp anonymous" },
    { label: "Site capture", keywords: "archive webpage snapshot" },
    { label: "Offline capture export", keywords: "archive export html" },
    { label: "Export diagnostics", keywords: "support debug report json" },
  ],
  about: [
    { label: "Version", keywords: "build release" },
    { label: "Platform", keywords: "os operating system" },
    { label: "License", keywords: "mit licence legal" },
    { label: "Copyright", keywords: "legal about" },
    { label: "Updates", keywords: "upgrade new version installer" },
  ],
};

function settingsMatches(q: string): { section: SectionId; label: string }[] {
  const needle = q.trim().toLowerCase();
  if (!needle) return [];
  const out: { section: SectionId; label: string }[] = [];
  for (const sec of SECTIONS) {
    for (const entry of SETTINGS_INDEX[sec.id]) {
      if (`${sec.label} ${entry.label} ${entry.keywords ?? ""}`.toLowerCase().includes(needle)) {
        out.push({ section: sec.id, label: entry.label });
      }
    }
  }
  return out;
}

function useSaved() {
  const [show, setShow] = useState(false);
  const flash = useCallback(() => {
    setShow(true);
    window.setTimeout(() => setShow(false), 1400);
  }, []);
  return { show, flash };
}

function SetRow({ label, desc, q, children, wide = false, search }: { label: ReactNode; desc?: string; q: string; children: ReactNode; wide?: boolean; search?: string }) {
  const needle = q.trim().toLowerCase();
  if (needle && !`${search ?? (typeof label === "string" ? label : "")} ${desc ?? ""}`.toLowerCase().includes(needle)) return null;
  return (
    <div className={`set-row ${wide ? "set-row-wide" : ""}`}>
      <div className="set-text">
        <div className="set-label">{label}</div>
        {desc ? <div className="set-desc">{desc}</div> : null}
      </div>
      <div className="set-control">{children}</div>
    </div>
  );
}

const SettingsDisabled = createContext(false);

function RSwitch({ checked, onChange, label, disabled }: { checked: boolean; onChange: (v: boolean) => void; label: string; disabled?: boolean }) {
  const gateDisabled = useContext(SettingsDisabled);
  return (
    <Switch.Root className="switch-root" checked={checked} onCheckedChange={onChange} disabled={disabled || gateDisabled} aria-label={label}>
      <Switch.Thumb className="switch-thumb" />
    </Switch.Root>
  );
}

function RSelect({ value, onChange, options, label, width = 180 }: {
  value: string;
  onChange: (v: string) => void;
  options: { value: string; label: string }[];
  label: string;
  width?: number;
}) {
  const gateDisabled = useContext(SettingsDisabled);
  return (
    <Select.Root value={value} onValueChange={onChange} disabled={gateDisabled}>
      <Select.Trigger className="select-trigger" style={{ width }} aria-label={label}>
        <Select.Value />
        <ChevronDownIcon />
      </Select.Trigger>
      <Select.Portal>
        <Select.Content className="select-content" position="popper" sideOffset={4}>
          <Select.Viewport>
            {options.map((o) => (
              <Select.Item key={o.value} value={o.value} className="select-item">
                <Select.ItemText>{o.label}</Select.ItemText>
              </Select.Item>
            ))}
          </Select.Viewport>
        </Select.Content>
      </Select.Portal>
    </Select.Root>
  );
}

function NumberRow({ value, min, max, onCommit, label }: {
  value: number; min: number; max: number; onCommit: (n: number) => void; label: string;
}) {
  const [text, setText] = useState(String(value));
  const [invalid, setInvalid] = useState(false);
  const errorId = useId();
  useEffect(() => { setText(String(value)); setInvalid(false); }, [value]);
  const commit = () => {
    const n = Number(text);
    if (!/^\d+$/.test(text) || !Number.isSafeInteger(n) || n < min || n > max) {
      setInvalid(true);
      return;
    }
    setInvalid(false);
    if (n === value) { setText(String(value)); return; }
    onCommit(n);
  };
  return (
    <div>
      <input
        className="input num-input"
        aria-label={label}
        aria-invalid={invalid || undefined}
        aria-describedby={invalid ? errorId : undefined}
        value={text}
        inputMode="numeric"
        onChange={(e) => { setText(e.target.value); setInvalid(false); }}
        onBlur={commit}
        onKeyDown={(e) => { if (e.key === "Enter") (e.target as HTMLInputElement).blur(); }}
      />
      {invalid ? <div id={errorId} className="muted-note" role="alert">Enter a whole number from {min} to {max}. The saved value is unchanged.</div> : null}
    </div>
  );
}

function TextRow({ value, onCommit, label, width = 300 }: {
  value: string; onCommit: (s: string) => void; label: string; width?: number;
}) {
  const [text, setText] = useState(value);
  useEffect(() => setText(value), [value]);
  return (
    <input
      className="input mono"
      style={{ width }}
      aria-label={label}
      value={text}
      onChange={(e) => setText(e.target.value)}
      onBlur={() => { if (text !== value) onCommit(text); }}
      onKeyDown={(e) => { if (e.key === "Enter") (e.target as HTMLInputElement).blur(); }}
    />
  );
}

function SectionHead({ title, sub, saved }: { title: string; sub: string; saved: boolean }) {
  return (
    <div>
      <div style={{ display: "flex", alignItems: "baseline", gap: 12 }}>
        <h1 className="set-title">{title}</h1>
        <span className={`saved-label ${saved ? "show" : ""}`}>Saved</span>
      </div>
      <p className="set-sub">{sub}</p>
    </div>
  );
}

export function SettingsView() {
  const rawSection = useStore((s) => s.settingsSection) || "general";
  const section = (rawSection === "media" ? "downloads" : rawSection) as SectionId;
  const setView = useStore((s) => s.setView);
  const [q, setQ] = useState("");
  // After picking a search result we keep q (so the row stays filtered
  // into view) but show the section instead of the results list.
  const [showResults, setShowResults] = useState(false);
  const searchRef = useRef<HTMLInputElement>(null);
  const navRef = useRef<HTMLElement>(null);
  const resultsRef = useRef<HTMLDivElement>(null);

  const needle = q.trim().toLowerCase();
  const matches = settingsMatches(q);
  const countFor = (id: SectionId) => matches.filter((m) => m.section === id).length;
  const visibleSections = needle
    ? SECTIONS.filter((sec) => countFor(sec.id) > 0 || sec.id === section)
    : SECTIONS;
  const searching = Boolean(needle) && showResults;

  const pick = (target: SectionId, label: string) => {
    setView("settings", target);
    setQ(label);
    setShowResults(false);
  };
  const clearSearch = () => { setQ(""); setShowResults(false); };

  // Roving focus in the nav: ArrowUp/Down, Home/End (buttons stay in the
  // tab order too, so plain Tab still works).
  const onNavKeyDown = (e: React.KeyboardEvent) => {
    if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(e.key)) return;
    const items = Array.from(navRef.current?.querySelectorAll<HTMLButtonElement>("button") ?? []);
    const idx = items.indexOf(document.activeElement as HTMLButtonElement);
    if (idx < 0 || items.length === 0) return;
    e.preventDefault();
    const next = e.key === "Home" ? 0
      : e.key === "End" ? items.length - 1
      : (idx + (e.key === "ArrowDown" ? 1 : -1) + items.length) % items.length;
    items[next]?.focus();
  };
  const onResultsKeyDown = (e: React.KeyboardEvent) => {
    if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;
    const items = Array.from(resultsRef.current?.querySelectorAll<HTMLButtonElement>("button[data-result]") ?? []);
    const idx = items.indexOf(document.activeElement as HTMLButtonElement);
    if (idx < 0 || items.length === 0) return;
    e.preventDefault();
    items[(idx + (e.key === "ArrowDown" ? 1 : -1) + items.length) % items.length]?.focus();
  };

  return (
    <div className="settings-view">
      <nav className="settings-nav" aria-label="Settings sections" ref={navRef} onKeyDown={onNavKeyDown}>
        {visibleSections.map((sec) => (
          <button
            key={sec.id}
            type="button"
            className={`side-item press ${section === sec.id ? "is-selected" : ""}`}
            aria-current={section === sec.id ? "page" : undefined}
            onClick={() => { setView("settings", sec.id); setShowResults(false); }}
          >
            <sec.Icon width={16} height={16} aria-hidden="true" />
            <span className="side-label">{sec.label}</span>
            {needle ? <span className="side-count" aria-label={`${countFor(sec.id)} matching settings`}>{countFor(sec.id)}</span> : null}
          </button>
        ))}
        {needle && visibleSections.length === 0 ? (
          <p className="settings-nav-empty">No sections match.</p>
        ) : null}
      </nav>
      <div className="settings-content" key={section}>
        <div className="search-wrap settings-search">
          <SearchIcon />
          <input
            ref={searchRef}
            className="input"
            type="search"
            placeholder="Search all settings"
            value={q}
            aria-label="Search all settings"
            onChange={(e) => { setQ(e.target.value); setShowResults(true); }}
            onFocus={() => { if (needle) setShowResults(true); }}
            onKeyDown={(e) => {
              if (e.key === "Escape") { e.preventDefault(); clearSearch(); }
              else if (e.key === "ArrowDown" && matches.length > 0) {
                e.preventDefault();
                setShowResults(true);
                window.requestAnimationFrame(() =>
                  resultsRef.current?.querySelector<HTMLButtonElement>("button[data-result]")?.focus());
              } else if (e.key === "Enter" && matches.length > 0) {
                e.preventDefault();
                const first = matches[0]; if (first) pick(first.section, first.label);
              }
            }}
          />
          {q ? (
            <button type="button" className="settings-search-clear" aria-label="Clear settings search"
              onClick={() => { clearSearch(); searchRef.current?.focus(); }}>×</button>
          ) : null}
        </div>
        <p className="settings-search-status" role="status" aria-live="polite">
          {searching
            ? matches.length === 0
              ? `No settings match “${q.trim()}”.`
              : `${matches.length} matching setting${matches.length === 1 ? "" : "s"} in ${new Set(matches.map((m) => m.section)).size} section${new Set(matches.map((m) => m.section)).size === 1 ? "" : "s"}. Press Enter for the first, or ArrowDown to browse.`
            : needle
              ? `Showing matches for “${q.trim()}” in this section.`
              : ""}
        </p>
        {searching ? (
          matches.length === 0 ? (
            <div className="settings-no-results">
              <p>No settings match “{q.trim()}”.</p>
              <Button size="sm" onClick={() => { clearSearch(); searchRef.current?.focus(); }}>Clear search</Button>
            </div>
          ) : (
            <div ref={resultsRef} onKeyDown={onResultsKeyDown}>
              {SECTIONS.filter((sec) => countFor(sec.id) > 0).map((sec) => (
                <div key={sec.id} className="settings-result-group">
                  <h2 className="settings-result-head">{sec.label}</h2>
                  {matches.filter((m) => m.section === sec.id).map((m) => (
                    <button key={`${m.section}-${m.label}`} type="button" data-result
                      className="settings-result press"
                      onClick={() => pick(m.section, m.label)}>
                      <span>{m.label}</span>
                      <span className="settings-result-section">{sec.label}</span>
                    </button>
                  ))}
                </div>
              ))}
            </div>
          )
        ) : (
          <SectionBody section={section} q={q} />
        )}
      </div>
    </div>
  );
}

function SectionBody({ section, q }: { section: SectionId; q: string }) {
  switch (section) {
    case "general": return <GeneralSection q={q} />;
    case "downloads": return <DownloadsSection q={q} />;
    case "torrents": return <TorrentSettingsSection q={q} />;
    case "appearance": return <AppearanceSection q={q} />;
    case "notifications": return <NotificationsSection q={q} />;
    case "browsers": return <BrowsersSection q={q} />;
    case "advanced": return <AdvancedSection q={q} />;
    case "about": return <AboutSection q={q} />;
    // Legacy `#settings/media` links and unknown sections land in
    // Downloads — media tools now live there (one download section).
    default: return <DownloadsSection q={q} />;
  }
}

function BackendSettingsGate({ children }: { children: React.ReactNode }) {
  const status = useStore((s) => s.settingsStatus);
  const lastKnown = useStore((s) => s.lastKnownSettings);
  const refresh = useStore((s) => s.refreshBackendSettings);
  if (!lastKnown) return status === "unavailable"
    ? <div role="alert"><p className="muted-note">Download settings could not be read. Their values are unknown.</p><Button size="sm" onClick={() => void refresh()}>Retry</Button></div>
    : (
      <div aria-busy="true" aria-label="Loading download settings" className="skel-stack">
        {[0, 1, 2, 3].map((i) => (
          <div className="skel-row" key={i}>
            <div className="skel" style={{ width: `${46 - i * 3}%` }} />
            <div className="skel" style={{ width: `${74 - i * 4}%`, height: 3 }} />
          </div>
        ))}
      </div>
    );
  const disabled = status !== "ready";
  return <>
    {status === "loading" ? <p className="muted-note" role="status">Saving or refreshing download settings…</p> : null}
    {status === "unavailable" ? <div role="alert"><p className="muted-note">Settings are unavailable. The displayed values may be out of date; a recent change may have been applied.</p><Button size="sm" onClick={() => void refresh()}>Retry</Button></div> : null}
    <SettingsDisabled.Provider value={disabled}><fieldset className="settings-fieldset" disabled={disabled} aria-label="Download settings">{children}</fieldset></SettingsDisabled.Provider>
  </>;
}

function GeneralSection({ q }: { q: string }) {
  const { show, flash } = useSaved();
  const settings = useStore((s) => s.settings ?? s.lastKnownSettings);
  const updateSettings = useStore((s) => s.updateSettings);
  const autostart = useStore((s) => s.autostart);
  const setAutostart = useStore((s) => s.setAutostart);
  const refreshAutostart = useStore((s) => s.refreshAutostart);
  const autostartBusy = useStore((s) => s.autostartBusy);
  const clipboardWatch = useStore((s) => s.clipboardWatch);
  const setClipboardWatch = useStore((s) => s.setClipboardWatch);
  const privacyPreferencesBusy = useStore((s) => s.privacyPreferencesBusy);
  const refreshPrivacyPreferences = useStore((s) => s.refreshPrivacyPreferences);

  const save = async (values: Record<string, unknown>) => {
    try { await updateSettings(values); flash(); }
    catch (e) { toast.error(errText(e)); }
  };

  return (
    <>
      <SectionHead title="General" sub="Startup, clipboard, and completion behaviour." saved={show} />
      <SetRow label="Start on login" desc="Launch Getrix when you sign in." q={q}>
        {autostart === null ? (
          <div className="field">
            <span className="muted-note" role="status">{autostartBusy ? "Checking…" : "Status unavailable"}</span>
            <Button size="sm" disabled={autostartBusy} onClick={() => void refreshAutostart().catch((e) => toast.error("Could not check login startup", { description: errText(e) }))}>Retry</Button>
          </div>
        ) : (
          <RSwitch label="Start on login" checked={autostart} disabled={autostartBusy} onChange={(v) => {
            void setAutostart(v).then(flash).catch((e) => toast.error("Could not confirm login startup", { description: errText(e) }));
          }} />
        )}
      </SetRow>
      <SetRow label="Watch clipboard for links" desc="Offer to add copied download links." q={q}>
        {clipboardWatch === null ? (
          <div className="field"><span className="muted-note" role="status">Preference unavailable</span>
            <Button size="sm" disabled={privacyPreferencesBusy} onClick={() => void refreshPrivacyPreferences().catch((e) => toast.error("Could not read preferences", { description: errText(e) }))}>Retry</Button>
          </div>
        ) : <RSwitch label="Watch clipboard for links" checked={clipboardWatch} disabled={privacyPreferencesBusy} onChange={(v) => {
          void setClipboardWatch(v).then(flash).catch((e) => toast.error("Could not confirm clipboard preference", { description: errText(e) }));
        }} />}
      </SetRow>
      <BackendSettingsGate><SetRow label="Auto-resume after restart" desc="Resume interrupted downloads when Getrix starts." q={q}>
        <RSwitch label="Auto-resume after restart" checked={settings?.auto_resume ?? true} onChange={(v) => void save({ auto_resume: v })} />
      </SetRow>
      <SetRow label="On complete" desc="What happens when a download finishes." q={q}>
        <RSelect
          label="On complete"
          value={settings?.on_complete ?? "notify"}
          onChange={(v) => void save({ on_complete: v })}
          options={[{ value: "none", label: "Nothing" }, { value: "notify", label: "Notify" }]}
        />
      </SetRow></BackendSettingsGate>
    </>
  );
}

function RemoteDashboardRow({ q }: { q: string }) {
  const [enabled, setEnabled] = useState(false);
  const [url, setUrl] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    void getTransport()
      .command<{ enabled: boolean; url?: string | null }>("remote_status", {})
      .then((s) => {
        setEnabled(Boolean(s.enabled));
        setUrl(s.url ?? null);
      })
      .catch(() => { /* row stays off; the toggle still works */ });
  }, []);
  const toggle = async (on: boolean) => {
    if (busy) return;
    setBusy(true);
    try {
      const res = await getTransport().command<{ enabled: boolean; url?: string | null }>("remote_set", { enabled: on });
      setEnabled(Boolean(res.enabled));
      setUrl(res.url ?? null);
      toast.success(on ? "Phone dashboard is on" : "Phone dashboard is off");
    } catch (e) {
      toast.error(errText(e));
    } finally {
      setBusy(false);
    }
  };
  const copyUrl = async () => {
    if (!url) return;
    try {
      await navigator.clipboard.writeText(url);
      toast.success("Dashboard URL copied");
    } catch (e) {
      toast.error(errText(e));
    }
  };
  return (
    <>
      <SetRow label="Phone dashboard" desc="Read-only status page for a phone on the same network. Off by default; stop it any time." q={q}>
        <RSwitch label="Phone dashboard" checked={enabled} disabled={busy} onChange={(v) => void toggle(v)} />
      </SetRow>
      {enabled && url ? (
        <SetRow label="Dashboard URL" desc="Open this link on your phone. It includes the access token, so keep it private." q={q}>
          <div style={{ display: "flex", gap: 6, alignItems: "center", maxWidth: 460 }}>
            <span
              className="mono"
              style={{ fontSize: "var(--text-xs)", overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap", flex: 1, userSelect: "all" }}
            >
              {url}
            </span>
            <Button size="sm" onClick={() => void copyUrl()}>
              <CopyIcon width={16} height={16} /> Copy
            </Button>
          </div>
        </SetRow>
      ) : null}
    </>
  );
}

function DownloadsSection({ q }: { q: string }) {
  const { t } = useTranslation();
  const { show, flash } = useSaved();
  const settings = useStore((s) => s.settings ?? s.lastKnownSettings);
  const updateSettings = useStore((s) => s.updateSettings);
  const categories = useStore((s) => s.categories);
  const refreshLists = useStore((s) => s.refreshLists);
  const [newCatName, setNewCatName] = useState("");
  const [newCatFolder, setNewCatFolder] = useState("");
  const [catBusy, setCatBusy] = useState(false);
  const save = async (values: Record<string, unknown>) => {
    try { await updateSettings(values); flash(); }
    catch (e) { toast.error(errText(e)); }
  };
  const addCategory = async () => {
    const name = newCatName.trim();
    if (!name || catBusy) return;
    setCatBusy(true);
    try {
      const folder = newCatFolder.trim();
      await getTransport().command("category_create", folder ? { name, save_path: folder } : { name });
      setNewCatName("");
      setNewCatFolder("");
      await refreshLists();
    } catch (e) { toast.error(errText(e)); }
    finally { setCatBusy(false); }
  };
  const deleteCategory = async (id: string) => {
    setCatBusy(true);
    try {
      await getTransport().command("category_delete", { id });
      await refreshLists();
    } catch (e) { toast.error(errText(e)); }
    finally { setCatBusy(false); }
  };
  const removeCategory = (id: string, name: string) => {
    if (catBusy) return;
    useStore.getState().askConfirm({
      title: t("settings.confirm_category_title"),
      body: t("settings.confirm_category_body", { name }),
      confirmLabel: t("settings.confirm_category_label"),
      danger: true,
      onConfirm: () => void deleteCategory(id),
    });
  };
  const updateCategory = async (id: string, patch: Record<string, unknown>) => {
    if (catBusy) return;
    setCatBusy(true);
    try {
      await getTransport().command("category_update", { id, ...patch });
      await refreshLists();
    } catch (e) { toast.error(errText(e)); }
    finally { setCatBusy(false); }
  };
  const browseFolder = async () => {
    try {
      const picked = await openDialog({
        directory: true,
        multiple: false,
        defaultPath: settings?.default_save_path || undefined,
      });
      if (typeof picked === "string" && picked) await save({ default_save_path: picked });
    } catch (e) { toast.error(errText(e)); }
  };
  return (
    <>
      <SectionHead title="Downloads" sub="Defaults for new downloads. Per-download values live in the details panel." saved={show} />
      <BackendSettingsGate><SetRow label="Default save folder" desc="New downloads land here unless a category overrides it." q={q}>
        <span style={{ display: "flex", gap: 8, alignItems: "center" }}>
          <TextRow label="Default save folder" value={settings?.default_save_path ?? ""} onCommit={(v) => void save({ default_save_path: v })} />
          <Button size="sm" onClick={() => void browseFolder()}>Browse…</Button>
        </span>
      </SetRow>
      <SetRow label="Extract ZIP files automatically" desc="Completed .zip downloads unpack into a folder next to the archive. The archive is kept." q={q}>
        <RSwitch label="Extract ZIP files automatically" checked={settings?.auto_extract ?? false} onChange={(v) => void save({ auto_extract: v })} />
      </SetRow>
      <SetRow label="Keep history" desc="How long the searchable download history is kept. Older entries are removed automatically." q={q}>
        <RSelect
          label="Keep history"
          value={String(settings?.history_retention_days ?? 0)}
          onChange={(v) => void save({ history_retention_days: Number(v) })}
          options={[
            { value: "0", label: "Forever" },
            { value: "30", label: "30 days" },
            { value: "90", label: "90 days" },
            { value: "365", label: "1 year" },
          ]}
        />
      </SetRow>
      <SetRow label="Max parallel downloads" desc="0 = unlimited. The queue manager starts downloads up to this count." q={q}>
        <NumberRow label="Max parallel downloads" value={settings?.max_parallel ?? 4} min={0} max={1000} onCommit={(n) => void save({ max_parallel: n })} />
      </SetRow>
      <SetRow label="Default connections" desc="Parallel connections per download, 1–32. More connections help when the server allows ranges." q={q}>
        <NumberRow label="Default connections" value={settings?.default_connections ?? 4} min={1} max={32} onCommit={(n) => void save({ default_connections: n })} />
      </SetRow></BackendSettingsGate>
      <SetRow wide label="When all downloads finish" desc="Choose what happens after the queue finishes. Changing the action cancels any pending countdown." q={q}><WhenDoneSetting /></SetRow>
      <SetRow wide label="Categories" desc="IDM-style: files land in Default folder / Category unless the category has its own folder (set at creation). New downloads are auto-assigned by file type." q={q}>
        <div style={{ display: "flex", flexDirection: "column", gap: 6, width: "100%" }}>
          {categories.length === 0 ? <span className="muted-note">No categories yet.</span> : null}
          {categories.map((c) => (
            <div key={c.id} style={{ display: "flex", gap: 8, alignItems: "center" }}>
              <input
                className="input"
                style={{ flex: 1, minWidth: 110 }}
                aria-label={`Category name: ${c.name}`}
                defaultValue={c.name}
                key={`${c.id}-name-${c.name}`}
                placeholder={c.name}
                disabled={catBusy}
                onBlur={(e) => {
                  const v = e.target.value.trim();
                  if (v && v !== c.name) void updateCategory(c.id, { name: v });
                  else e.target.value = c.name;
                }}
                onKeyDown={(e) => { if (e.key === "Enter") (e.target as HTMLInputElement).blur(); }}
              />
              <input
                className="input mono"
                style={{ flex: 2, minWidth: 150, fontSize: "var(--text-sm)" }}
                aria-label={`Category folder: ${c.name}`}
                defaultValue={c.save_path ?? ""}
                key={`${c.id}-path-${c.save_path ?? ""}`}
                placeholder={`${settings?.default_save_path ?? "…"}/${c.name}`}
                title={c.save_path ?? "Default subfolder of the download folder"}
                disabled={catBusy}
                onBlur={(e) => {
                  const v = e.target.value.trim();
                  if (v !== (c.save_path ?? "")) void updateCategory(c.id, { save_path: v });
                }}
                onKeyDown={(e) => { if (e.key === "Enter") (e.target as HTMLInputElement).blur(); }}
              />
              <Button size="sm" disabled={catBusy} onClick={() => void removeCategory(c.id, c.name)}>Remove</Button>
            </div>
          ))}
          <div style={{ display: "flex", gap: 6, marginTop: 4 }}>
            <input
              className="input"
              style={{ flex: 1 }}
              aria-label="New category name"
              placeholder="New category name"
              value={newCatName}
              onChange={(e) => setNewCatName(e.target.value)}
              onKeyDown={(e) => { if (e.key === "Enter") void addCategory(); }}
            />
            <input
              className="input mono"
              style={{ flex: 2 }}
              aria-label="Category folder (optional)"
              placeholder="Folder path (optional)"
              value={newCatFolder}
              onChange={(e) => setNewCatFolder(e.target.value)}
              onKeyDown={(e) => { if (e.key === "Enter") void addCategory(); }}
            />
            <Button size="sm" loading={catBusy} onClick={() => void addCategory()}>Add</Button>
          </div>
        </div>
      </SetRow>
      <div style={{ marginTop: 28, paddingTop: 20, borderTop: "1px solid var(--border, rgba(128,128,128,.25))" }}>
        <h2 className="set-title" style={{ fontSize: "var(--text-lg)" }}>Network</h2>
        <p className="set-sub">Direct download limits and the local API.</p>
      </div>
      <BackendSettingsGate><SetRow label="Global direct download limit" desc="Total across direct downloads, in bytes per second. 0 = unlimited. Media downloads are not included." q={q}>
        <div style={{ display: "flex", gap: 6, alignItems: "center", flexWrap: "wrap", marginBottom: 6 }}>
          {[
            { label: "Unlimited", bps: 0 },
            { label: "10 MB/s", bps: 10_000_000 },
            { label: "5 MB/s", bps: 5_000_000 },
            { label: "1 MB/s", bps: 1_000_000 },
          ].map((preset) => (
            <button
              key={preset.bps}
              type="button"
              className={(settings?.global_speed_limit_bps ?? 0) === preset.bps ? "mode-chip is-active" : "mode-chip"}
              onClick={() => void save({ global_speed_limit_bps: preset.bps })}
            >
              {preset.label}
            </button>
          ))}
        </div>
        <NumberRow label="Global direct download limit (bytes per second)" value={settings?.global_speed_limit_bps ?? 0} min={0} max={1000000000000} onCommit={(n) => void save({ global_speed_limit_bps: n })} />
      </SetRow></BackendSettingsGate>
      <SetRow label="Loopback API" desc="The API is configured to listen on the local machine with a per-install token. This label does not verify an extension or CLI connection." q={q}>
        <span className="status-pill">127.0.0.1</span>
      </SetRow>
      <RemoteDashboardRow q={q} />
      <BackendSettingsGate><SetRow label="Proxy" desc="Global proxy for direct downloads and media, applied right away; torrents use it after the torrent engine restarts and need socks5:// or socks5h:// (with an http proxy torrents are blocked, never direct). Empty = no proxy. Example: socks5://127.0.0.1:1080" q={q}>
        <TextRow label="Proxy URL" width={340} value={settings?.proxy_url ?? ""} onCommit={(s) => void save({ proxy_url: s.trim() })} />
      </SetRow></BackendSettingsGate>
      <VideoToolsSection q={q} />
    </>
  );
}

function TorrentSettingsSection({ q }: { q: string }) {
  const { show, flash } = useSaved();
  const settings = useStore((s) => s.settings ?? s.lastKnownSettings);
  const updateSettings = useStore((s) => s.updateSettings);
  const save = async (values: Record<string, unknown>) => {
    try { await updateSettings(values); flash(); }
    catch (e) { toast.error(errText(e)); }
  };
  return <>
    <SectionHead title="Torrents" sub="Torrent network settings and limits." saved={show} />
    <BackendSettingsGate><SetRow label="Listening port" desc="0 selects an automatic port. Changes take effect when the torrent engine restarts." q={q}><NumberRow label="Torrent listening port" value={settings?.torrent_listen_port ?? 0} min={0} max={65535} onCommit={(n) => void save({ torrent_listen_port: n })} /></SetRow>
    <SetRow label="DHT" desc="Enable distributed peer discovery. Changes take effect when the torrent engine restarts." q={q}><RSwitch label="Enable DHT" checked={settings?.torrent_dht_enabled ?? true} onChange={(enabled) => void save({ torrent_dht_enabled: enabled })} /></SetRow>
    <SetRow label="Global download limit" desc="Shared download limit in bytes per second; 0 means unlimited." q={q}><NumberRow label="Torrent global download limit (bytes per second)" value={settings?.global_speed_limit_bps ?? 0} min={0} max={1000000000000} onCommit={(n) => void save({ global_speed_limit_bps: n })} /></SetRow>
    </BackendSettingsGate><SetRow label="Per-torrent upload and download limits" desc="Open a torrent's Speed tab to change its limits." q={q}><span className="status-pill">Per torrent</span></SetRow>
  </>;
}

/* P12: swatches mirror tokens.css (dark + light variants) so the preview
   card shows the colour the preset will actually use in the current theme. */
const ACCENT_PRESETS = [
  { id: "default", label: "Amber", swatch: "oklch(72% 0.17 45)", swatchLight: "oklch(52% 0.17 45)" },
  { id: "blue", label: "Blue", swatch: "oklch(68% 0.14 255)", swatchLight: "oklch(50% 0.17 255)" },
  { id: "green", label: "Green", swatch: "oklch(70% 0.15 150)", swatchLight: "oklch(48% 0.15 150)" },
  { id: "purple", label: "Purple", swatch: "oklch(70% 0.14 300)", swatchLight: "oklch(51% 0.16 300)" },
  { id: "rose", label: "Rose", swatch: "oklch(70% 0.15 15)", swatchLight: "oklch(51% 0.18 15)" },
  { id: "teal", label: "Teal", swatch: "oklch(70% 0.12 190)", swatchLight: "oklch(48% 0.13 190)" },
] as const;

function applyAccentPreview(id: string) {
  if (id && id !== "default") document.documentElement.dataset["accent"] = id;
  else delete document.documentElement.dataset["accent"];
}

/* Live preview: hovering or keyboard-focusing a swatch applies that accent
   to the whole app immediately; leaving restores the saved accent. Click /
   Enter / Space commits through the store (persisted). */
function AccentPicker({ accent, onPick }: { accent: string; onPick: (id: string) => void }) {
  const [preview, setPreview] = useState<string | null>(null);
  const accentRef = useRef(accent);
  accentRef.current = accent;
  const isLight = document.documentElement.dataset["theme"] === "light";
  const endPreview = useCallback(() => {
    setPreview(null);
    applyAccentPreview(accentRef.current);
  }, []);
  // Never leave a hovered-but-uncommitted accent behind on unmount.
  useEffect(() => () => applyAccentPreview(accentRef.current), []);
  const shown = preview ?? accent;
  return (
    <div>
      <div className="accent-swatches" role="radiogroup" aria-label="Accent color"
        onMouseLeave={endPreview}>
        {ACCENT_PRESETS.map((preset) => {
          const selected = accent === preset.id;
          const color = isLight ? preset.swatchLight : preset.swatch;
          return (
            <button
              key={preset.id}
              type="button"
              role="radio"
              aria-checked={selected}
              aria-label={`${preset.label} accent${selected ? " (selected)" : ""}`}
              className={`accent-swatch press ${selected ? "is-selected" : ""} ${preview === preset.id ? "is-previewing" : ""}`}
              onMouseEnter={() => { setPreview(preset.id); applyAccentPreview(preset.id); }}
              onFocus={() => { setPreview(preset.id); applyAccentPreview(preset.id); }}
              onBlur={endPreview}
              onClick={() => { onPick(preset.id); setPreview(null); }}
            >
              <span className="accent-swatch-preview" aria-hidden="true" style={{ background: color }}>
                <span className="accent-swatch-bar" />
                <span className="accent-swatch-dot" />
              </span>
              <span className="accent-swatch-label">
                {preset.label}
                {selected ? <span className="accent-swatch-check" aria-hidden="true">✓</span> : null}
              </span>
            </button>
          );
        })}
      </div>
      <p className="accent-preview-note" role="status" aria-live="polite">
        {preview && preview !== accent
          ? `Previewing ${ACCENT_PRESETS.find((x) => x.id === preview)?.label} — click to keep it, move away to restore ${ACCENT_PRESETS.find((x) => x.id === accent)?.label ?? "Amber"}.`
          : `${ACCENT_PRESETS.find((x) => x.id === shown)?.label ?? "Amber"} selected. Hover or focus a swatch to preview it live.`}
      </p>
    </div>
  );
}

function AppearanceSection({ q }: { q: string }) {
  const { show, flash } = useSaved();
  const theme = useStore((s) => s.theme);
  const setTheme = useStore((s) => s.setTheme);
  const motion = useStore((s) => s.motion);
  const setMotion = useStore((s) => s.setMotion);
  const accent = useStore((s) => s.accent);
  const setAccent = useStore((s) => s.setAccent);
  const mode = useStore((s) => s.mode);
  const setMode = useStore((s) => s.setMode);
  const density = useStore((s) => s.density);
  const language = useStore((s) => s.language);
  const setLanguage = useStore((s) => s.setLanguage);
  const { t } = useTranslation();
  const setDensity = useStore((s) => s.setDensity);
  return (
    <>
      <SectionHead title="Appearance" sub="Theme, interface density, and motion." saved={show} />
      <SetRow label={t("settings.theme")} desc={t("settings.theme_desc")} q={q} search="Theme dark light system">
        <RSelect label={t("settings.theme")} value={theme} onChange={(v) => { void setTheme(v as ThemePref).then(flash).catch((e) => toast.error(errText(e))); }}
          options={[
            { value: "system", label: t("settings.theme_system") },
            { value: "dark", label: t("settings.theme_dark") },
            { value: "light", label: t("settings.theme_light") },
          ]} />
      </SetRow>
      <SetRow label="Interface mode" desc="Advanced adds queues, rules, history, categories, and extra detail tabs." q={q}>
        <RSelect label="Interface mode" value={mode} onChange={(v) => { void setMode(v as ModePref).then(flash).catch((e) => toast.error(errText(e))); }}
          options={[{ value: "simple", label: "Simple" }, { value: "advanced", label: "Advanced" }]} />
      </SetRow>
      <SetRow label="Motion" desc="Reduced keeps opacity fades only. Off is instant. Keyboard actions never animate." q={q}>
        <RSelect label="Motion" value={motion} onChange={(v) => { void setMotion(v as MotionPref).then(flash).catch((e) => toast.error(errText(e))); }}
          options={[{ value: "full", label: "Full" }, { value: "reduced", label: "Reduced" }, { value: "off", label: "Off" }]} />
      </SetRow>
      <SetRow label={t("settings.language")} desc={t("settings.language_desc")} q={q} search="Language locale">
        <select
          className="input"
          aria-label={t("settings.language")}
          value={language}
          onChange={(e) => { void setLanguage(e.target.value).catch((e2) => toast.error(errText(e2))); }}
          style={{ minWidth: 180 }}
        >
          <option value="">{t("settings.language_system")}</option>
          {LANGUAGES.map((l) => (
            <option key={l.code} value={l.code}>{l.label}</option>
          ))}
        </select>
      </SetRow>
      <SetRow label="Density" desc="Row height in the downloads list." q={q}>
        <RSelect label="Density" value={density} onChange={(v) => { void setDensity(v as DensityPref).then(flash).catch((e) => toast.error(errText(e))); }}
          options={[{ value: "comfortable", label: "Comfortable (56px)" }, { value: "compact", label: "Compact (40px)" }]} />
      </SetRow>
      <SetRow wide label="Accent color" desc="Colour of buttons, progress bars, and highlights. Hover or focus a swatch to preview it across the app; click to keep it." q={q}>
        <AccentPicker accent={accent} onPick={(id) => { void setAccent(id).then(flash).catch((e) => toast.error(errText(e))); }} />
      </SetRow>
    </>
  );
}

function NotificationsSection({ q }: { q: string }) {
  const { show, flash } = useSaved();
  const notifications = useStore((s) => s.notifications);
  const setNotifications = useStore((s) => s.setNotifications);
  const privacyPreferencesBusy = useStore((s) => s.privacyPreferencesBusy);
  const refreshPrivacyPreferences = useStore((s) => s.refreshPrivacyPreferences);
  const { t } = useTranslation();
  return (
    <>
      <SectionHead title={t("settings.notifications")} sub={t("settings.notifications_sub")} saved={show} />
      <SetRow label={t("settings.native_notifications")} desc={t("settings.native_notifications_desc")} q={q} search="Native notifications">
        {notifications === null ? (
          <div className="field"><span className="muted-note" role="status">Preference unavailable</span>
            <Button size="sm" disabled={privacyPreferencesBusy} onClick={() => void refreshPrivacyPreferences().catch((e) => toast.error("Could not read preferences", { description: errText(e) }))}>Retry</Button>
          </div>
        ) : <RSwitch label="Native notifications" checked={notifications} disabled={privacyPreferencesBusy} onChange={(v) => {
          void setNotifications(v).then(flash).catch((e) => toast.error("Could not confirm notification preference", { description: errText(e) }));
        }} />}
      </SetRow>
      <SetRow label="In-app toasts" desc="Completion and failure notices appear when their events reach the app window." q={q}>
        <span className="status-pill">In app</span>
      </SetRow>
      <SetRow label="Completion sound" desc="Sounds are off by default." q={q}>
        <RSwitch label="Completion sound" checked={false} disabled onChange={() => undefined} />
      </SetRow>
    </>
  );
}

function BrowsersSection({ q }: { q: string }) {
  const [status, setStatus] = useState<BrowserStatus | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [repairBusy, setRepairBusy] = useState(false);
  // Persistent last-repair result: the toast alone is easy to miss, and
  // a Repair click with no visible outcome reads as "did nothing".
  const [lastRepair, setLastRepair] = useState<string | null>(null);

  const revealExtensions = async () => {
    try { await invoke("reveal_extension_files"); }
    catch (e) { toast.error(errText(e)); }
  };
  // Per-browser Install: open the bundled extension files and say exactly
  // where this browser loads them from (no store listing exists yet).
  const installFor = async (name: string, family: "chrome" | "firefox", page: string) => {
    await revealExtensions();
    toast.info(`Install the Getrix extension in ${name}`, {
      description: family === "firefox"
        ? "Unzip the firefox file shown, then open about:debugging → This Firefox → Load Temporary Add-on and pick manifest.json."
        : `Unzip the chrome file shown, then open ${page}, turn on Developer mode, and choose Load unpacked.`,
      duration: 12000,
    });
  };
  const copyExtensionId = async () => {
    try {
      await navigator.clipboard.writeText("imdbbkcepopjmgojcpmaacnbgeocbgcd");
      toast.success("Extension ID copied");
    } catch (e) { toast.error(errText(e)); }
  };
  const repairing = useRef(false);
  const refreshSequence = useRef(0);

  const load = useCallback(async (opts?: { silent?: boolean }) => {
    const sequence = ++refreshSequence.current;
    if (!opts?.silent) setLoading(true);
    try {
      const next = await Promise.race([
        getTransport().browserStatus(),
        new Promise<never>((_, reject) =>
          window.setTimeout(() => reject(new Error("Browser status is taking longer than expected.")), 6000)),
      ]);
      if (sequence === refreshSequence.current) { setStatus(next); setError(null); }
    } catch (e) {
      if (sequence === refreshSequence.current) setError(errText(e));
    } finally {
      if (sequence === refreshSequence.current && !opts?.silent) setLoading(false);
    }
  }, []);
  useEffect(() => { void load(); return () => { ++refreshSequence.current; }; }, [load]);

  // The extension heartbeat is live: MV3 backgrounds sleep when idle, so
  // re-read quietly while this section is open instead of only on manual
  // Refresh.
  useEffect(() => {
    const id = window.setInterval(() => { void load({ silent: true }); }, 5000);
    return () => window.clearInterval(id);
  }, [load]);

  const repair = async () => {
    if (repairing.current) return;
    repairing.current = true; setRepairBusy(true);
    try {
      const written = await getTransport().repairManifests();
      if (written === 0) {
        setLastRepair("Last repair: no completed manifest operations were reported. Check the statuses above.");
        toast.message("No completed manifest operations were reported", { description: "Some files or registrations may still have changed. Check the status below." });
      } else {
        setLastRepair(`Last repair: ${written} browser registration${written === 1 ? "" : "s"} written.`);
        toast.success(`${written} browser registration${written === 1 ? "" : "s"} written`, { description: "Statuses above were refreshed; extension connectivity has not been verified." });
      }
      await load();
    } catch (e) {
      setLastRepair("Last repair could not be confirmed. Refresh the status before retrying.");
      setError(`Repair could not be confirmed: ${errText(e)}`);
      toast.error("Manifest repair could not be confirmed", { description: "Some changes may have been applied. Refresh the status before retrying." });
    } finally { repairing.current = false; setRepairBusy(false); }
  };

  const developer = useStore((s) => s.developer);
  const ext = status?.extension;
  const extAge = (secs: number) => (secs < 60 ? `${secs}s ago` : secs < 3600 ? `${Math.round(secs / 60)}m ago` : `${Math.round(secs / 3600)}h ago`);
  const browserRow = (key: "chrome" | "firefox" | "firefox_flatpak" | "firefox_snap" | "chrome_flatpak" | "brave" | "vivaldi" | "edge" | "opera" | "chromium", name: string) => {
    const entry = status?.[key];
    // A manifest file can outlive the browser that would read it (startup
    // repair writes it eagerly, uninstallers leave profiles behind), so
    // "Ready" is only honest when the browser itself is present.
    const phantom = !!entry?.manifest && entry?.detected === false;
    // Per-browser heartbeat: only present when that browser's extension
    // identified itself. Flatpak/Snap variants share the base identity.
    const identityKey: string = key.startsWith("firefox") ? "firefox" : key.startsWith("chrome") ? "chrome" : key;
    const seen = ext?.browsers?.[identityKey];
    const contact = seen?.connected
      ? "Extension connected now."
      : seen?.last_seen_secs != null
        ? `Extension last seen ${extAge(seen.last_seen_secs)}. Opening its popup reconnects it.`
        : ext?.connected || ext?.last_seen_secs != null
          ? // Aggregate contact exists but the browser was not identified
            // (older extension): say so instead of guessing which row.
            `No identified contact from ${name} yet. An extension${ext.connected ? " is connected" : ` was last seen ${extAge(ext.last_seen_secs ?? 0)}`}, but it did not say which browser — update the extension for per-browser status.`
          : `No contact from ${name} yet. Install the extension, then open its popup once.`;
    const baseDesc = developer && entry?.path
      ? `Manifest path: ${entry.path}${entry.note ? `. ${entry.note}` : ""}`
      : phantom
        ? "The manifest file exists, but this browser was not detected on this system. It applies automatically if the browser is installed later."
        : entry?.note
          ? entry.note
          : entry?.manifest
            ? "Getrix registered its native messaging manifest for this browser."
            : "No Getrix manifest was found for this browser yet. Try Repair.";
    const family = identityKey === "firefox" ? "firefox" : "chrome";
    const page = ({ chrome: "chrome://extensions", brave: "brave://extensions", edge: "edge://extensions", opera: "opera://extensions", vivaldi: "vivaldi://extensions", chromium: "chrome://extensions", firefox: "about:debugging" } as Record<string, string>)[identityKey] ?? "chrome://extensions";
    const pill = !status
      ? (loading ? "Loading…" : "Unavailable")
      : seen?.connected
        ? "Connected"
        : seen?.last_seen_secs != null
          ? `Seen ${extAge(seen.last_seen_secs)}`
          : phantom
            ? "Not installed"
            : entry?.manifest
              ? "Registered"
              : entry
                ? "Not found"
                : "Not reported";
    return (
      <SetRow
        key={key}
        search={name}
        label={<span className="set-label-with-icon"><BrowserIcon browser={key} />{name}</span>}
        desc={`${baseDesc} ${contact}`}
        q={q}
      >
        <span className="browser-row-control" style={{ display: "flex", gap: 8, alignItems: "center" }}>
          <span className={`status-pill ${seen?.connected || (entry?.manifest && !phantom && !seen) ? "is-ok" : ""}`}>{pill}</span>
          <Button size="sm" onClick={() => void installFor(name, family, page)}>Install extension</Button>
        </span>
      </SetRow>
    );
  };

  return (
    <>
      <SectionHead title="Browsers" sub="Each row shows registration on disk plus that browser extension's live heartbeat (Connected / last seen) once it identifies itself. Older extensions only report aggregate contact, labelled as such." saved={false} />
      {error ? <p role="alert" className="set-desc">Browser status is unavailable{status ? "; previously displayed information may be out of date" : ""}: {error}</p> : null}
      {browserRow("chrome", "Google Chrome")}
      {browserRow("firefox", "Mozilla Firefox")}
      {/* Flatpak/Snap are Linux packaging; showing these rows on
          Windows/macOS left them permanently "Not reported". */}
      {status?.platform === "linux" ? browserRow("firefox_flatpak", "Firefox Flatpak") : null}
      {status?.platform === "linux" ? browserRow("firefox_snap", "Firefox Snap") : null}
      {status?.platform === "linux" ? browserRow("chrome_flatpak", "Chrome Flatpak") : null}
      {browserRow("brave", "Brave")}
      {browserRow("vivaldi", "Vivaldi")}
      {browserRow("edge", "Microsoft Edge")}
      {browserRow("opera", "Opera")}
      {browserRow("chromium", "Chromium")}
      <SetRow label="Native bridge" desc={
        status?.bridge?.mode === "missing"
          ? status.bridge.note ?? "No host executable was found. Browser connections will not work."
          : status?.bridge?.mode === "app"
            ? developer
              ? `Host binary: ${status.bridge.path ?? ""}. The Getrix executable doubles as the native-messaging host; no sidecar is required.`
              : "The Getrix app itself answers browser extension connections; no extra component is required."
            : developer && status?.bridge?.path
              ? `Host binary: ${status.bridge.path}`
              : "A dedicated bridge binary answers browser extension connections."
      } q={q}>
        <span className={`status-pill ${status?.bridge?.mode && status.bridge.mode !== "missing" ? "is-ok" : ""}`}>
          {!status ? (loading ? "Loading…" : "Unavailable") : status.bridge?.mode === "sidecar" ? "Ready" : status.bridge?.mode === "app" ? "Ready" : "Missing"}
        </span>
      </SetRow>
      <SetRow label="Extension connection" desc={
        ext?.connected
          ? "The browser extension is talking to Getrix right now."
          : ext?.last_seen_secs != null
            ? `Last heartbeat ${extAge(ext.last_seen_secs)}. Browsers sleep idle extensions, and opening the popup reconnects it right away.`
            : "No heartbeat received yet. Open the extension popup once to confirm the extension can reach Getrix."
      } q={q}>
        <span className={`status-pill ${ext?.connected ? "is-ok" : ""}`}>
          {!status ? (loading ? "Loading…" : "Unavailable") : ext?.connected ? "Connected" : ext?.last_seen_secs != null ? `Seen ${extAge(ext.last_seen_secs)}` : "Not seen yet"}
        </span>
      </SetRow>
      <SetRow label="Manifest status" desc="Refresh checks the reported manifest paths; it does not connect to a browser." q={q}>
        <Button size="sm" loading={loading} disabled={repairBusy} onClick={() => void load()}>Refresh</Button>
      </SetRow>
      <SetRow label="Repair browser integration" desc={`Writes native messaging manifests and browser registrations where possible and attempts to register Getrix link schemes. This does not install an extension or verify a connection.${lastRepair ? ` ${lastRepair}` : ""}`} q={q}>
        <Button size="sm" loading={repairBusy} disabled={loading} onClick={() => void repair()}>{repairBusy ? "Repairing…" : "Repair manifests"}</Button>
      </SetRow>
      <SetRow label="Safari" desc={status?.safari.note ?? "Safari support is not available yet."} q={q}>
        <span className="status-pill">Not yet available</span>
      </SetRow>
      <SetRow label="Install extension" desc="Bundled zips: Chromium browsers (Chrome, Brave, Edge, Vivaldi, Opera, Chromium) — unzip chrome/, then chrome://extensions → Developer mode → Load unpacked. Firefox — unzip firefox/, then about:debugging → Load Temporary Add-on → manifest.json." q={q}>
        <span style={{ display: "flex", gap: 8, alignItems: "center" }}>
          <span className="status-pill">Local builds</span>
          <Button size="sm" onClick={() => void revealExtensions()}>Show files</Button>
          <Button size="sm" onClick={() => void copyExtensionId()}>Copy ID</Button>
        </span>
      </SetRow>
    </>
  );
}

function VideoToolsSection({ q }: { q: string }) {
  const developer = useStore((s) => s.developer);
  const [components, setComponents] = useState<ComponentInfo[] | null>(null);
  const [registryStaging, setRegistryStaging] = useState<{ present: boolean; path: string } | null>(null);
  const [componentStaging, setComponentStaging] = useState<{ paths: string[]; incomplete: boolean } | null>(null);
  const [componentStagingError, setComponentStagingError] = useState<string | null>(null);
  const [unregisteredPaths, setUnregisteredPaths] = useState<{ paths: string[]; incomplete: boolean } | null>(null);
  const [unregisteredError, setUnregisteredError] = useState<string | null>(null);
  const [updates, setUpdates] = useState<Record<string, ComponentUpdate>>({});
  const [busy, setBusy] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [statusError, setStatusError] = useState<string | null>(null);
  const [stagingError, setStagingError] = useState<string | null>(null);
  const actionInFlight = useRef(false);
  const refreshSequence = useRef(0);

  const load = useCallback(async () => {
    const sequence = ++refreshSequence.current;
    setLoading(true);
    const [list, staging, componentPaths, unregistered] = await Promise.allSettled([
      Promise.resolve().then(() => getTransport().command<{ items: ComponentInfo[] }>("components_list")),
      Promise.resolve().then(() => getTransport().command<{ present: boolean; path: string }>("components_registry_staging_status")),
      Promise.resolve().then(() => getTransport().command<{ paths: string[]; incomplete: boolean }>("components_staging_paths")),
      Promise.resolve().then(() => getTransport().command<{ paths: string[]; incomplete: boolean }>("components_unregistered_paths")),
    ]);
    if (sequence !== refreshSequence.current) return;
    if (list.status === "fulfilled" && list.value && Array.isArray(list.value.items)) {
      setComponents(list.value.items); setStatusError(null);
    } else {
      setComponents(null);
      setStatusError(list.status === "rejected" ? errText(list.reason) : "Component list was not returned");
    }
    if (staging.status === "fulfilled" && typeof staging.value?.present === "boolean" && typeof staging.value.path === "string") {
      setRegistryStaging(staging.value); setStagingError(null);
    } else {
      setRegistryStaging(null);
      setStagingError(staging.status === "rejected" ? errText(staging.reason) : "Staging status was not returned");
    }
    if (componentPaths.status === "fulfilled" && componentPaths.value && Array.isArray(componentPaths.value.paths) && componentPaths.value.paths.every((path) => typeof path === "string") && typeof componentPaths.value.incomplete === "boolean") {
      setComponentStaging(componentPaths.value); setComponentStagingError(null);
    } else {
      setComponentStaging(null);
      setComponentStagingError(componentPaths.status === "rejected" ? errText(componentPaths.reason) : "Staging paths were not returned");
    }
    if (unregistered.status === "fulfilled" && unregistered.value && Array.isArray(unregistered.value.paths) && unregistered.value.paths.every((path) => typeof path === "string") && typeof unregistered.value.incomplete === "boolean") {
      setUnregisteredPaths(unregistered.value); setUnregisteredError(null);
    } else {
      setUnregisteredPaths(null);
      setUnregisteredError(unregistered.status === "rejected" ? errText(unregistered.reason) : "Unregistered paths were not returned");
    }
    setLoading(false);
  }, []);

  useEffect(() => { void load(); return () => { ++refreshSequence.current; }; }, [load]);

  // Background first-run download / auto-update: refresh while any
  // tool is installing so the rows settle without a manual refresh.
  const anyInstalling = Boolean(components?.some((c) => c.installing));
  useEffect(() => {
    if (!anyInstalling) return;
    const timer = window.setInterval(() => void load(), 3000);
    return () => window.clearInterval(timer);
  }, [anyInstalling, load]);

  const act = (name: string, fn: () => Promise<unknown>, done: string) => async () => {
    if (actionInFlight.current) return;
    actionInFlight.current = true; setBusy(name); setUpdates({});
    try {
      await fn();
      toast.success(done);
      await load();
    } catch (e) {
      // Keep the last known status on screen: clearing it made every
      // Install button disappear after one failed operation.
      setStatusError("The operation could not be confirmed. Its outcome may be unknown; refresh before retrying.");
      toast.error("Component operation could not be confirmed", { description: errText(e) });
    } finally {
      actionInFlight.current = false; setBusy(null);
    }
  };

  const checkUpdates = async () => {
    if (actionInFlight.current) return;
    actionInFlight.current = true; setBusy("check"); setUpdates({});
    try {
      const res = await getTransport().command<{ items: ComponentUpdate[] }>("components_check", { force: true });
      if (!Array.isArray(res.items)) throw new Error("Update results were not returned");
      const map: Record<string, ComponentUpdate> = {};
      for (const item of res.items) if (item && typeof item.name === "string") map[item.name] = item;
      setUpdates(map);
    } catch (e) {
      toast.error("Could not check for updates", { description: errText(e) });
    } finally {
      actionInFlight.current = false; setBusy(null);
    }
  };

  const describe = (c: ComponentInfo | undefined): string => {
    if (!components) return loading ? "Loading component status…" : "Component status unavailable.";
    if (!c) return "Component status not reported.";
    if (c.installing) return "Downloading the latest version in the background…";
    if (c.binary_path) return `Managed version ${c.version ?? "unknown"}${c.channel ? ` (${c.channel})` : ""}`;
    if (c.version && c.system_path) return developer ? `Managed version ${c.version} has no available binary; system copy found at ${c.system_path}.` : `Managed version ${c.version} has no available binary; a system copy was found.`;
    if (c.version) return `Managed version ${c.version} is recorded, but its binary was not found.`;
    if (c.system_path) return developer ? `System copy found at ${c.system_path}; its version was not checked.` : "A system copy was found; its version was not checked.";
    if (c.install_error) return `Download failed (${c.install_error}). Getrix retries automatically in the background.`;
    return "Not installed yet. Getrix downloads it automatically in the background.";
  };

  return (
    <>
      <div style={{ marginTop: 28, paddingTop: 20, borderTop: "1px solid var(--border, rgba(128,128,128,.25))" }}>
        <h2 className="set-title" style={{ fontSize: "var(--text-lg)" }}>Media tools</h2>
        <p className="set-sub">Media downloads via yt-dlp. The tools are not bundled: Getrix downloads the latest yt-dlp, Deno and FFmpeg in the background on first run (retrying until they are installed), checks every download against the publisher checksum, and keeps them updated automatically, so they stay current without any action from you.</p>
      </div>
      {statusError ? <p role="alert" className="set-desc">Component status is unavailable{developer ? `: ${statusError}` : "."}</p> : null}
      {["yt-dlp", "deno", "ffmpeg"].map((name) => {
        const c = components?.find((item) => item.name === name);
        const binaryReported = Boolean(c && (c.binary_path || c.system_path));
        const update = updates[name];
        return (
          <SetRow key={name} label={name} desc={describe(c)} q={q}>
            {update?.checked && update.latest ? (
              <span className="status-pill">Latest published: {update.latest}{update.current ? (update.update_available ? " · differs from managed" : " · matches managed") : " · no managed version reported"}</span>
            ) : null}
            {components && c ? (
              <>
                <Button size="sm" variant={binaryReported ? "secondary" : "primary"} loading={busy === name || Boolean(c.installing)} disabled={Boolean(c.installing)} onClick={act(name, () => getTransport().command("components_install", { name }), `${name} update accepted`)}>
                  {binaryReported ? "Update to latest" : "Install"}
                </Button>
                {c.version ? <Button size="sm" variant="ghost" onClick={act(name, () => getTransport().command("components_rollback", { name }), `${name} rollback accepted`)}>Roll back</Button> : null}
              </>
            ) : null}
          </SetRow>
        );
      })}
      {developer ? (
        <SetRow label="Registry staging" desc={registryStaging?.present ? `A staging path was observed at ${registryStaging.path}. It may belong to an active or interrupted operation; do not remove it while an operation could be active.` : registryStaging ? "No registry staging path was observed at the last refresh. This does not rule out other interrupted files." : stagingError ? `Staging status could not be read: ${stagingError}` : "Staging status has not been reported."} q={q}>
          <span className="status-pill">{loading ? "Refreshing…" : registryStaging ? (registryStaging.present ? "Path present" : "Not observed") : "Unavailable"}</span>
        </SetRow>
      ) : null}
      {developer ? (
        <>
          <SetRow wide label="Component staging paths" desc={componentStagingError ? `Could not inspect staging paths: ${componentStagingError}` : "Paths observed at the last refresh may belong to active or interrupted operations. They are not classified as safe to remove; other recovery files may exist."} q={q}>
            <div>
              <span className="status-pill">{loading ? "Refreshing…" : componentStaging ? `${componentStaging.paths.length} observed${componentStaging.incomplete ? " · scan incomplete" : ""}` : "Unavailable"}</span>
              {componentStaging?.paths.length ? <details className="component-staging-list"><summary>Show observed paths</summary><ul>{componentStaging.paths.map((path, index) => <li key={`${index}-${path}`} className="mono">{path}</li>)}</ul></details> : null}
            </div>
          </SetRow>
          <SetRow wide label="Paths not in the registry" desc={unregisteredError ? `Could not inspect component paths: ${unregisteredError}` : "Paths observed outside the current readable registry may be in use, incomplete or unrelated. This does not identify files that are safe to remove; the scan can race active operations."} q={q}>
            <div>
              <span className="status-pill">{loading ? "Refreshing…" : unregisteredPaths ? `${unregisteredPaths.paths.length} observed${unregisteredPaths.incomplete ? " · scan incomplete" : ""}` : "Unavailable"}</span>
              {unregisteredPaths?.paths.length ? <details className="component-staging-list"><summary>Show observed paths</summary><ul>{unregisteredPaths.paths.map((path, index) => <li key={`${index}-${path}`} className="mono">{path}</li>)}</ul></details> : null}
            </div>
          </SetRow>
        </>
      ) : null}
      <SetRow label="Component status" desc="Refresh the reported managed and system paths." q={q}>
        <Button size="sm" loading={loading} disabled={busy !== null} onClick={() => void load()}>Refresh</Button>
      </SetRow>
      <SetRow label="Check for updates" desc="Contacts the component publishers now for the latest versions; system-installed versions are not compared." q={q}>
        <Button size="sm" loading={busy === "check"} onClick={() => void checkUpdates()}>Check now</Button>
      </SetRow>
    </>
  );
}

function useAppInfo() {
  const [info, setInfo] = useState<AppInfo | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const sequence = useRef(0);
  const load = useCallback(async () => {
    const current = ++sequence.current;
    setLoading(true);
    setError(null);
    setInfo(null);
    try {
      const result = await getTransport().appInfo();
      if (sequence.current === current) setInfo(result);
    } catch (e) {
      if (sequence.current === current) setError(errText(e) || "Unknown error");
    } finally {
      if (sequence.current === current) setLoading(false);
    }
  }, []);
  useEffect(() => {
    void load();
    return () => { sequence.current += 1; };
  }, [load]);
  return { info, loading, error, load };
}

function AppInfoError({ error, retry }: { error: string | null; retry: () => void }) {
  const developer = useStore((s) => s.developer);
  if (!error) return null;
  return (
    <div role="alert" className="set-desc">
      App information could not be read{developer ? `: ${error}` : "."}{" "}
      <Button size="sm" onClick={retry}>Retry</Button>
    </div>
  );
}

function AdvancedSection({ q }: { q: string }) {
  const { info, loading, error, load } = useAppInfo();
  const safeMode = useStore((s) => s.safeMode);
  const developer = useStore((s) => s.developer);
  const setDeveloper = useStore((s) => s.setDeveloper);
  const setShortcutsOpen = useStore((s) => s.setShortcutsOpen);
  const setOnboardingOpen = useStore((s) => s.setOnboardingOpen);

  const copy = async (text: string, what: string) => {
    try {
      await navigator.clipboard.writeText(text);
      toast.success(`${what} copied`);
    } catch (e) {
      toast.error(errText(e));
    }
  };

  const exportDiagnostics = () => {
    if (!info) return;
    const payload = JSON.stringify({ app: { version: info.version, platform: info.platform, linux: info.linux, safeMode: info.safeMode }, exportedAt: new Date().toISOString() }, null, 2);
    void copy(payload, "Diagnostics");
  };

  return (
    <>
      <SectionHead title="Advanced" sub="Shortcuts, data locations, and recovery." saved={false} />
      <AppInfoError error={error} retry={() => void load()} />
      <SetRow label="Keyboard shortcuts" desc="Every action, remappable later. The command palette (Ctrl+K) reaches everything." q={q}>
        <Button size="sm" onClick={() => setShortcutsOpen(true)}>View shortcuts</Button>
      </SetRow>
      <SetRow label="Developer options" desc="Show technical details throughout the interface: file paths, raw error messages, and diagnostic rows." q={q}>
        <RSwitch label="Developer options" checked={developer} onChange={(v) => void setDeveloper(v).catch((e) => toast.error(errText(e)))} />
      </SetRow>
      <SetRow label="Data folder" desc={developer ? "Database, discovery file, and logs live here." : "Where Getrix keeps its database and local files."} q={q}>
        {developer ? (
          <>
            <span className="mono" style={{ maxWidth: 340, overflowWrap: "anywhere", textAlign: "right" }}>{info?.dataDir ?? (loading ? "Loading…" : "Unavailable")}</span>
            <IconButtonRow disabled={!info} label="Copy data folder path" onClick={() => info && void copy(info.dataDir, "Path")} />
          </>
        ) : (
          <span className="status-pill">On this device</span>
        )}
      </SetRow>
      {developer ? (
        <SetRow label="Database" desc="SQLite database path. Automatic backup restore is not currently offered." q={q}>
          <span className="mono" style={{ maxWidth: 340, overflowWrap: "anywhere", textAlign: "right" }}>{info?.dbPath ?? (loading ? "Loading…" : "Unavailable")}</span>
          <IconButtonRow disabled={!info} label="Copy database path" onClick={() => info && void copy(info.dbPath, "Path")} />
        </SetRow>
      ) : null}
      <SetRow label="Safe mode" desc={developer ? "Launch with --safe-mode to avoid automatically requeuing interrupted downloads and repairing browser manifests at startup. Already-queued downloads may still start; manual repair remains available." : "Troubleshooting mode: skips automatic requeuing of interrupted downloads and startup repairs. Already-queued downloads may still start."} q={q}>
        <span className={`status-pill ${safeMode ? "is-ok" : ""}`}>{safeMode ? "Active now" : "Off"}</span>
      </SetRow>
      <SetRow label="Setup guide" desc="Re-run the six-step welcome flow." q={q}>
        <Button size="sm" onClick={() => setOnboardingOpen(true)}>Replay</Button>
      </SetRow>
      <SetRow label="FTP retrieval" desc="Retrieve an anonymous plaintext FTP file." q={q} wide>
        <ExperimentalFtp />
      </SetRow>
      <SetRow label="Site capture" desc="Create an experimental raw site capture." q={q} wide>
        <ExperimentalSiteCapture />
      </SetRow>
      <SetRow label="Offline capture export" desc="Export an existing experimental raw capture to text-only HTML." q={q} wide>
        <ExperimentalOfflineExport />
      </SetRow>
      <SetRow label="Export diagnostics" desc="Copies app version, platform, safe-mode status and export time as JSON. Settings and local paths are not included; review before sharing." q={q}>
        <Button size="sm" disabled={!info} onClick={exportDiagnostics}>Copy JSON</Button>
      </SetRow>
    </>
  );
}

function IconButtonRow({ label, onClick, disabled }: { label: string; onClick: () => void; disabled?: boolean }) {
  return (
    <Button size="sm" variant="ghost" aria-label={label} onClick={onClick} disabled={disabled}>
      <CopyIcon width={16} height={16} />
    </Button>
  );
}

function AboutSection({ q }: { q: string }) {
  const { info, loading, error, load } = useAppInfo();
  const { t } = useTranslation();
  return (
    <>
      <SectionHead title={t("settings.about_title")} sub={t("settings.about_sub")} saved={false} />
      <AppInfoError error={error} retry={() => void load()} />
      <SetRow label="Version" desc="Desktop shell and engine." q={q}>
        <span className="mono">{info?.version ?? (loading ? "Loading…" : "Unavailable")}</span>
      </SetRow>
      <SetRow label="Platform" desc="Operating system detected at runtime." q={q}>
        <span className="mono">{info?.platform ?? (loading ? "Loading…" : "Unavailable")}</span>
      </SetRow>
      <SetRow label="License" desc="Getrix is released under the MIT licence." q={q}>
        <span className="mono">MIT</span>
      </SetRow>
      <SetRow label={t("settings.about_copyright_label")} desc={t("settings.about_copyright_desc")} q={q} search="Copyright">
        <span>🍍 Made in Love with Pineapple<br />© 2026 Orin Developers</span>
      </SetRow>
      <SetRow label="Updates" desc="Getrix updates with its installer. In-app update checks are not available yet." q={q}>
        <Button size="sm" disabled>Check for updates</Button>
      </SetRow>
    </>
  );
}
