import * as DropdownMenu from "@radix-ui/react-dropdown-menu";
import { useEffect, useState } from "react";
import { toast } from "sonner";
import { useStore } from "../lib/store";
import { errText, isTauriRuntime } from "../lib/transport";
import { Button, IconButton } from "./Button";
import { BellIcon, CheckIcon, DownloadIcon, MenuIcon, SearchIcon } from "./icons";
import { formatSpeed } from "../lib/format";
import { useConceptStats } from "./ConceptHome";
import { useEasedNumber } from "../lib/useEasedNumber";
import { Wordmark } from "./Logo";
import { useTranslation } from "react-i18next";
import { NotificationPanel } from "./NotificationPanel";
import { useNotifications } from "../lib/notifications";

/**
 * In-app main menu (Windows/Linux). The native menu bar rendered white
 * against the Rim dark theme, so those platforms get this hamburger in
 * the header instead; macOS keeps its native menu (platform convention)
 * and this button is hidden there. Every former native-menu action is
 * reachable here with its shortcut shown; shortcuts themselves are
 * handled in App.tsx.
 */
function MainMenu() {
  const setView = useStore((s) => s.setView);
  const setSidebarFilter = useStore((s) => s.setSidebarFilter);
  const openAdd = useStore((s) => s.openAdd);
  const clipboardUrl = useStore((s) => s.clipboardUrl);
  const setPaletteOpen = useStore((s) => s.setPaletteOpen);
  const setShortcutsOpen = useStore((s) => s.setShortcutsOpen);
  const theme = useStore((s) => s.theme);
  const setTheme = useStore((s) => s.setTheme);
  const downloads = useStore((s) => s.downloads);
  const pauseAll = useStore((s) => s.pauseAll);
  const resumeAll = useStore((s) => s.resumeAll);
  const mod = /Mac/i.test(navigator.platform) ? "⌘" : "Ctrl+";

  const item = (label: string, shortcut: string | null, onSelect: () => void, checked?: boolean) => (
    <DropdownMenu.Item className="menu-item" onSelect={onSelect}>
      <span className="mi-check">{checked ? <CheckIcon width={14} height={14} /> : null}</span>
      <span>{label}</span>
      {shortcut ? <span className="mi-key">{shortcut}</span> : null}
    </DropdownMenu.Item>
  );
  const label = (text: string) => <DropdownMenu.Label className="menu-label">{text}</DropdownMenu.Label>;
  const sep = () => <DropdownMenu.Separator className="menu-sep" />;
  const edit = (cmd: string) => () => { document.execCommand(cmd); };

  return (
    <DropdownMenu.Root>
      <DropdownMenu.Trigger asChild>
        <IconButton label="Main menu" variant="ghost"><MenuIcon /></IconButton>
      </DropdownMenu.Trigger>
      <DropdownMenu.Portal>
        <DropdownMenu.Content className="menu-content main-menu" align="start" sideOffset={6}>
          {label("File")}
          {item("New Download…", `${mod}N`, () => openAdd(clipboardUrl ?? undefined, { deferProbe: Boolean(clipboardUrl) }))}
          {item("Settings…", `${mod},`, () => setView("settings"))}
          {item("Close Window", null, () => {
            void import("@tauri-apps/api/window")
              .then((m) => m.getCurrentWindow().close())
              .catch(() => window.close());
          })}
          {sep()}
          {label("Edit")}
          {item("Undo", `${mod}Z`, edit("undo"))}
          {item("Redo", `${mod}Shift+Z`, edit("redo"))}
          {item("Cut", `${mod}X`, edit("cut"))}
          {item("Copy", `${mod}C`, edit("copy"))}
          {item("Paste", `${mod}V`, edit("paste"))}
          {item("Select All", `${mod}A`, edit("selectAll"))}
          {sep()}
          {label("View")}
          {item("Toggle Details", `${mod}I`, () => window.dispatchEvent(new CustomEvent("getrix:toggle-details")))}
          {item("Command Palette…", `${mod}K`, () => setPaletteOpen(true))}
          {item("Pause All / Resume All", `${mod}Shift+P`, () => {
            const anyActive = downloads.some((d) => d.state === "downloading" || d.state === "probing");
            void (anyActive ? pauseAll() : resumeAll());
          })}
          {item("Theme: System", null, () => void setTheme("system").catch((e) => toast.error(errText(e))), theme === "system")}
          {item("Theme: Dark", null, () => void setTheme("dark").catch((e) => toast.error(errText(e))), theme === "dark")}
          {item("Theme: Light", null, () => void setTheme("light").catch((e) => toast.error(errText(e))), theme === "light")}
          {sep()}
          {label("Go")}
          {item("All Downloads", null, () => { setView("downloads"); setSidebarFilter({ kind: "all" }); })}
          {item("History", null, () => setView("history"))}
          {item("Media", null, () => setView("media"))}
          {item("Torrents", null, () => setView("torrents"))}
          {item("Queues", null, () => setView("queues"))}
          {sep()}
          {label("Help")}
          {item("Keyboard Shortcuts", "?", () => setShortcutsOpen(true))}
          {item("About Getrix", null, () => setView("settings", "about"))}
        </DropdownMenu.Content>
      </DropdownMenu.Portal>
    </DropdownMenu.Root>
  );
}

/**
 * P10: search filter chips. Each chip is just a token in the existing
 * query language (App.tsx parseQuery: type:/status:/size:), so chips,
 * typed operators and saved filters all stay one mechanism. Clicking a
 * chip sets that group's token (replacing any sibling), clicking the
 * active chip clears it; plain terms and other operators are preserved.
 */
const FILTER_CHIP_GROUPS: { label: string; key: string; chips: { label: string; token: string }[] }[] = [
  {
    label: "Type",
    key: "type",
    chips: [
      { label: "Video", token: "type:video" },
      { label: "Audio", token: "type:audio" },
      { label: "Image", token: "type:image" },
      { label: "Archive", token: "type:archive" },
      { label: "App", token: "type:app" },
    ],
  },
  {
    label: "State",
    key: "status",
    chips: [
      { label: "Downloading", token: "status:downloading" },
      { label: "Queued", token: "status:queued" },
      { label: "Paused", token: "status:paused" },
      { label: "Completed", token: "status:completed" },
      { label: "Failed", token: "status:failed" },
    ],
  },
  {
    label: "Size",
    key: "size",
    chips: [
      { label: "> 100 MB", token: "size:>100mb" },
      { label: "> 1 GB", token: "size:>1gb" },
      { label: "< 100 MB", token: "size:<100mb" },
    ],
  },
];

function toggleChipToken(query: string, key: string, token: string): string {
  const tokens = query.trim().split(/\s+/).filter(Boolean);
  const wasActive = tokens.some((tok) => tok.toLowerCase() === token);
  const rest = tokens.filter((tok) => !new RegExp(`^${key}:`, "i").test(tok));
  return (wasActive ? rest : [...rest, token]).join(" ");
}

function SearchFilterChips() {
  const searchQuery = useStore((s) => s.searchQuery);
  const setSearchQuery = useStore((s) => s.setSearchQuery);
  const tokens = searchQuery.trim().split(/\s+/).filter(Boolean).map((tok) => tok.toLowerCase());
  return (
    <div className="search-chips" role="group" aria-label="Search filters">
      {FILTER_CHIP_GROUPS.map((group) => (
        <span className="search-chip-group" key={group.key}>
          <span className="search-chip-group-label" aria-hidden="true">{group.label}</span>
          {group.chips.map((chip) => {
            const active = tokens.includes(chip.token);
            return (
              <button
                key={chip.token}
                type="button"
                className={`search-chip${active ? " is-active" : ""}`}
                aria-pressed={active}
                title={chip.token}
                onClick={() => setSearchQuery(toggleChipToken(searchQuery, group.key, chip.token))}
              >
                {chip.label}
              </button>
            );
          })}
        </span>
      ))}
    </div>
  );
}


/**
 * Caption buttons for the frameless Windows/Linux window, drawn in app
 * colors at the header's right edge (Windows caption size 46px, full
 * header height). macOS keeps native traffic lights overlaid at the
 * left (titleBarStyle: Overlay), so this renders nothing there.
 * Close goes through the normal close path (hide to tray).
 */
function WindowControls() {
  const [maximized, setMaximized] = useState(false);
  useEffect(() => {
    if (!isTauriRuntime()) return;
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    void import("@tauri-apps/api/window").then(async (m) => {
      const win = m.getCurrentWindow();
      const sync = () => { void win.isMaximized().then(setMaximized).catch(() => undefined); };
      sync();
      const off = await win.onResized(sync).catch(() => undefined);
      if (cancelled) off?.(); else unlisten = off;
    }).catch(() => undefined);
    return () => { cancelled = true; unlisten?.(); };
  }, []);
  if (!isTauriRuntime()) return null;
  const act = (fn: (win: import("@tauri-apps/api/window").Window) => Promise<void>) => () => {
    void import("@tauri-apps/api/window").then((m) => fn(m.getCurrentWindow())).catch(() => undefined);
  };
  return (
    <div className="window-controls" role="group" aria-label="Window controls">
      <button type="button" className="wc-btn" aria-label="Minimize" title="Minimize"
        onClick={act((w) => w.minimize())}>
        <svg width="11" height="11" viewBox="0 0 11 11" aria-hidden="true"><path d="M1 5.5h9" stroke="currentColor" strokeWidth="1.1" /></svg>
      </button>
      <button type="button" className="wc-btn" aria-label={maximized ? "Restore" : "Maximize"} title={maximized ? "Restore" : "Maximize"}
        onClick={act((w) => w.toggleMaximize())}>
        {maximized ? (
          <svg width="11" height="11" viewBox="0 0 11 11" aria-hidden="true"><path d="M3 3.5V1.5h6.5V8H8M1.5 3.5h6V9.5h-6z" fill="none" stroke="currentColor" strokeWidth="1.1" /></svg>
        ) : (
          <svg width="11" height="11" viewBox="0 0 11 11" aria-hidden="true"><rect x="1.5" y="1.5" width="8" height="8" fill="none" stroke="currentColor" strokeWidth="1.1" /></svg>
        )}
      </button>
      <button type="button" className="wc-btn wc-close" aria-label="Close" title="Close"
        onClick={act((w) => w.close())}>
        <svg width="11" height="11" viewBox="0 0 11 11" aria-hidden="true"><path d="M1.5 1.5l8 8M9.5 1.5l-8 8" stroke="currentColor" strokeWidth="1.1" /></svg>
      </button>
    </div>
  );
}

export function TopBar() {
  const { t } = useTranslation();
  const searchQuery = useStore((s) => s.searchQuery);
  const setSearchQuery = useStore((s) => s.setSearchQuery);
  const savedFilters = useStore((s) => s.savedFilters);
  const saveFilter = useStore((s) => s.saveFilter);
  const openAdd = useStore((s) => s.openAdd);
  const clipboardUrl = useStore((s) => s.clipboardUrl);
  const isMac = /Mac/i.test(navigator.platform);
  const view = useStore((s) => s.view);
  const setPaletteOpen = useStore((s) => s.setPaletteOpen);
  const conceptStats = useConceptStats();
  const easedSpeed = useEasedNumber(conceptStats.speed);
  const [searchFocused, setSearchFocused] = useState(false);
  const [notifOpen, setNotifOpen] = useState(false);
  const { unread: notifUnread } = useNotifications();

  const trimmedQuery = searchQuery.trim();
  const querySaved = trimmedQuery !== "" && savedFilters.some((f) => f.query === trimmedQuery);
  // Chips float under the search box (no topbar height change) while the
  // search is focused or a query is active, so applied filters stay
  // visible; only in the list views the query actually filters.
  const chipsOpen = (view === "downloads" || view === "history") && (searchFocused || trimmedQuery !== "");

  return (
    <header className={`topbar${isMac ? " topbar--mac" : ""}`} data-tauri-drag-region>
      {!isMac ? <MainMenu /> : null}
      <Wordmark />
      <div
        className="search-anchor topbar-search"
        onFocus={() => setSearchFocused(true)}
        onBlur={(e) => { if (!e.currentTarget.contains(e.relatedTarget as Node | null)) setSearchFocused(false); }}
      >
        <div className="search-wrap">
          <SearchIcon />
          <input
            id="topbar-search"
            className="input"
            type="search"
            placeholder={t("toolbar.search_hint_concept", { defaultValue: "Search downloads, links…" })}
            aria-label={t("toolbar.search")}
            title={t("toolbar.search_help")}
            value={searchQuery}
            onChange={(e) => setSearchQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Escape") {
                setSearchQuery("");
                (e.target as HTMLInputElement).blur();
              }
            }}
          />
          <button type="button" className="search-kbd" aria-label="Open command palette"
            title="Command palette" onClick={() => setPaletteOpen(true)}>
            {isMac ? "⌘ K" : "Ctrl K"}
          </button>
        </div>
        {chipsOpen ? <SearchFilterChips /> : null}
      </div>
      {trimmedQuery !== "" && !querySaved ? (
        <Button
          size="sm"
          title="Save this search under Saved views in the sidebar"
          onClick={() => { void saveFilter(trimmedQuery).then(() => toast.success("Filter saved")).catch((e) => toast.error(errText(e))); }}
        >
          Save filter
        </Button>
      ) : null}
      <div className="spacer" data-tauri-drag-region />
      <span className="speed-pill" aria-label={`Download speed ${formatSpeed(easedSpeed)}`}>
        <DownloadIcon /> {formatSpeed(easedSpeed)}
      </span>
      <button type="button" className="topbar-bell" title="Notifications"
        aria-label={notifUnread > 0 ? `Notifications, ${notifUnread} unread` : "Notifications"}
        onClick={() => setNotifOpen(true)}>
        <BellIcon width={18} height={18} />
        {notifUnread > 0 && <span className="topbar-bell-badge" aria-hidden="true">{notifUnread > 9 ? "9+" : notifUnread}</span>}
      </button>
      {notifOpen && <NotificationPanel onClose={() => setNotifOpen(false)} />}
      {!isMac ? <WindowControls /> : null}
    </header>
  );
}
