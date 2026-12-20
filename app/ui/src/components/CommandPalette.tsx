import { toast } from "sonner";
import { errText } from "../lib/transport";
import * as Dialog from "@radix-ui/react-dialog";
import { Command } from "cmdk";
import { useMemo } from "react";
import { resolveThemePref, useStore } from "../lib/store";
import type { ViewName } from "../lib/types";
import { CheckIcon, ClockIcon, DownloadIcon, FileIcon, GaugeIcon, LayersIcon, ListIcon, PlayIcon, PauseIcon, SearchIcon, SlidersIcon } from "./icons";
import { useTranslation } from "react-i18next";

/** Command palette (Ctrl/Cmd+K): fuzzy actions, no animation (docs/04 §4.2). */
export function CommandPalette() {
  const { t } = useTranslation();
  const open = useStore((s) => s.paletteOpen);
  const setOpen = useStore((s) => s.setPaletteOpen);
  const downloads = useStore((s) => s.downloads);
  const setView = useStore((s) => s.setView);
  const setSidebarFilter = useStore((s) => s.setSidebarFilter);
  const setSelected = useStore((s) => s.setSelected);
  const openAdd = useStore((s) => s.openAdd);
  const pauseAll = useStore((s) => s.pauseAll);
  const resumeAll = useStore((s) => s.resumeAll);
  const bulkAction = useStore((s) => s.bulkAction);
  const theme = useStore((s) => s.theme);
  const setTheme = useStore((s) => s.setTheme);
  const setShortcutsOpen = useStore((s) => s.setShortcutsOpen);
  const clipboardUrl = useStore((s) => s.clipboardUrl);

  const close = () => setOpen(false);
  const go = (view: ViewName, section?: string) => () => { close(); setView(view, section); };

  const shownDownloads = useMemo(() => downloads.slice(0, 60), [downloads]);

  return (
    <Dialog.Root open={open} onOpenChange={setOpen}>
      <Dialog.Portal>
        <Dialog.Overlay className="overlay palette-root" />
        <Dialog.Content className="palette-root" aria-describedby={undefined} onOpenAutoFocus={(e) => e.preventDefault()}>
          <Dialog.Title className="visually-hidden">{t("palette.title")}</Dialog.Title>
          <Command className="palette-box" loop>
            <div className="palette-input-row">
              <SearchIcon />
              <Command.Input className="palette-input" placeholder={t("palette.placeholder")} aria-label={t("palette.search")} autoFocus />
            </div>
            <Command.List className="palette-list">
              <Command.Empty className="palette-empty">{t("palette.empty")}</Command.Empty>

              <Command.Group heading={t("palette.actions")}>
                <Command.Item className="palette-item" value="add download url link new" onSelect={() => { close(); openAdd(clipboardUrl ?? undefined, { deferProbe: Boolean(clipboardUrl) }); }}>
                  <DownloadIcon /> {t("palette.add_download")} <span className="p-key">Ctrl+N</span>
                </Command.Item>
                <Command.Item className="palette-item" value="pause all" disabled={bulkAction !== null} onSelect={() => { close(); void pauseAll(); }}>
                  <PauseIcon /> {t("palette.pause_all")} <span className="p-key">Ctrl+Shift+P</span>
                </Command.Item>
                <Command.Item className="palette-item" value="resume all" disabled={bulkAction !== null} onSelect={() => { close(); void resumeAll(); }}>
                  <PlayIcon /> {t("palette.resume_all")} <span className="p-key">Ctrl+Shift+P</span>
                </Command.Item>
                <Command.Item className="palette-item" value="toggle theme dark light system" onSelect={() => {
                  close();
                  const resolved = theme === "system" ? resolveThemePref("system") : theme;
                  void setTheme(resolved === "dark" ? "light" : "dark").catch((e) => toast.error(errText(e)));
                }}>
                  <GaugeIcon /> {t("palette.toggle_theme")} <span className="p-key">{theme === "system" ? t("onboarding.theme_system") : theme === "dark" ? t("onboarding.theme_light") : t("onboarding.theme_dark")}</span>
                </Command.Item>
                <Command.Item className="palette-item" value="keyboard shortcuts keys help" onSelect={() => { close(); setShortcutsOpen(true); }}>
                  <ListIcon /> {t("palette.shortcuts")} <span className="p-key">?</span>
                </Command.Item>
              </Command.Group>

              <Command.Group heading={t("palette.navigate")}>
                <Command.Item className="palette-item" value="go downloads all list" onSelect={() => { close(); setView("downloads"); setSidebarFilter({ kind: "all" }); }}>
                  <DownloadIcon /> {t("palette.all_downloads")}
                </Command.Item>
                <Command.Item className="palette-item" value="go downloading active" onSelect={() => { close(); setView("downloads"); setSidebarFilter({ kind: "state", state: "downloading" }); }}>
                  <GaugeIcon /> {t("nav.downloading")}
                </Command.Item>
                <Command.Item className="palette-item" value="go queued waiting" onSelect={() => { close(); setView("downloads"); setSidebarFilter({ kind: "state", state: "queued" }); }}>
                  <ClockIcon /> {t("nav.queued")}
                </Command.Item>
                <Command.Item className="palette-item" value="go completed done" onSelect={() => { close(); setView("downloads"); setSidebarFilter({ kind: "state", state: "completed" }); }}>
                  <CheckIcon /> {t("nav.completed")}
                </Command.Item>
                <Command.Item className="palette-item" value="go failed errors" onSelect={() => { close(); setView("downloads"); setSidebarFilter({ kind: "state", state: "failed" }); }}>
                  <FileIcon /> {t("nav.failed")}
                </Command.Item>
                <Command.Item className="palette-item" value="go settings preferences" onSelect={go("settings")}>
                  <SlidersIcon /> {t("nav.settings")} <span className="p-key">Ctrl+,</span>
                </Command.Item>
                <Command.Item className="palette-item" value="go settings browsers extension chrome firefox" onSelect={go("settings", "browsers")}>
                  <SlidersIcon /> {t("palette.settings_browsers")}
                </Command.Item>
                <Command.Item className="palette-item" value="go settings appearance theme motion" onSelect={go("settings", "appearance")}>
                  <SlidersIcon /> {t("palette.settings_appearance")}
                </Command.Item>
                <Command.Item className="palette-item" value="go queues parallel" onSelect={go("queues")}>
                  <LayersIcon /> {t("nav.queues")}
                </Command.Item>
                <Command.Item className="palette-item" value="go rules automation" onSelect={go("rules")}>
                  <ListIcon /> {t("nav.rules")}
                </Command.Item>
                <Command.Item className="palette-item" value="go history completed failed" onSelect={go("history")}>
                  <ClockIcon /> {t("nav.history")}
                </Command.Item>
              </Command.Group>

              {shownDownloads.length > 0 ? (
                <Command.Group heading={t("palette.downloads")}>
                  {shownDownloads.map((d) => (
                    <Command.Item
                      key={d.id}
                      className="palette-item"
                      value={`download ${d.name} ${d.url}`}
                      onSelect={() => {
                        close();
                        setView("downloads");
                        setSidebarFilter({ kind: "all" });
                        setSelected(d.id);
                      }}
                    >
                      <FileIcon /> {d.name} <span className="p-key">{d.state}</span>
                    </Command.Item>
                  ))}
                </Command.Group>
              ) : null}
            </Command.List>
          </Command>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
