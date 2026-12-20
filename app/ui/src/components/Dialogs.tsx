import * as Dialog from "@radix-ui/react-dialog";
import { useEffect, useMemo, useRef, useState } from "react";
import { useStore } from "../lib/store";
import { Button } from "./Button";
import { SearchIcon } from "./icons";
import { useTranslation } from "react-i18next";

/** Restore focus to the invoker when a programmatic dialog closes (U3). */
function useFocusReturn(open: boolean) {
  const lastFocus = useRef<HTMLElement | null>(null);
  useEffect(() => {
    if (open) {
      lastFocus.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
      return;
    }
    const el = lastFocus.current;
    lastFocus.current = null;
    if (!el) return;
    const id = window.requestAnimationFrame(() => {
      if (document.contains(el)) el.focus();
      else document.querySelector<HTMLDivElement>(".table-scroll")?.focus();
    });
    return () => window.cancelAnimationFrame(id);
  }, [open]);
}

export function ConfirmDialog() {
  const { t } = useTranslation();
  const confirm = useStore((s) => s.confirm);
  const askConfirm = useStore((s) => s.askConfirm);
  const open = confirm !== null;
  useFocusReturn(open);
  return (
    <Dialog.Root open={open} onOpenChange={(o) => { if (!o) askConfirm(null); }}>
      <Dialog.Portal>
        <Dialog.Overlay className="overlay" />
        <Dialog.Content className="dialog-content" style={{ width: 440 }} aria-describedby={undefined}>
          <div className="dialog-head">
            <div style={{ flex: 1 }}>
              <Dialog.Title className="dialog-title">{confirm?.title}</Dialog.Title>
              <Dialog.Description className="dialog-desc">{confirm?.body}</Dialog.Description>
            </div>
          </div>
          <div className="dialog-foot">
            <Button variant="ghost" autoFocus onClick={() => askConfirm(null)}>{t("common.cancel")}</Button>
            <Button
              variant={confirm?.danger ? "danger" : "primary"}
              onClick={() => {
                const fn = confirm?.onConfirm;
                askConfirm(null);
                fn?.();
              }}
            >
              {confirm?.confirmLabel ?? t("common.confirm")}
            </Button>
          </div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

const SHORTCUT_KEYS: [string, string][] = [
  ["shortcuts.add_url", "Ctrl+N"],
  ["shortcuts.paste_add", "Ctrl+V"],
  ["shortcuts.palette", "Ctrl+K"],
  ["shortcuts.search", "Ctrl+F"],
  ["shortcuts.pause_resume_selected", "Space"],
  ["shortcuts.pause_resume_all", "Ctrl+Shift+P"],
  ["shortcuts.open_file", "Enter"],
  ["shortcuts.reveal", "Ctrl+Enter"],
  ["shortcuts.remove_list", "Delete"],
  ["shortcuts.undo_remove", "Ctrl+Z"],
  ["shortcuts.delete_file", "Shift+Delete"],
  ["shortcuts.toggle_details", "Ctrl+I"],
  ["shortcuts.settings", "Ctrl+,"],
  ["shortcuts.select_all", "Ctrl+A"],
  ["shortcuts.navigate", "↑ ↓ PgUp PgDn Home End"],
  ["shortcuts.navigate_vim", "j / k"],
  ["shortcuts.open_details_key", "e"],
  ["shortcuts.go_menu", "g then d / h / m / t / q / r / c / s"],
  ["shortcuts.back_forward", "Alt+← / Alt+→"],
  ["shortcuts.this_sheet", "?"],
];

export function ShortcutsDialog() {
  const { t } = useTranslation();
  const open = useStore((s) => s.shortcutsOpen);
  const setOpen = useStore((s) => s.setShortcutsOpen);
  const [q, setQ] = useState("");
  useFocusReturn(open);
  const rows = useMemo(() => {
    const needle = q.trim().toLowerCase();
    const resolved = SHORTCUT_KEYS.map(([k, b]) => [t(k), b] as [string, string]);
    if (!needle) return resolved;
    return resolved.filter(([a, b]) => a.toLowerCase().includes(needle) || b.toLowerCase().includes(needle));
  }, [q, t]);

  return (
    <Dialog.Root open={open} onOpenChange={setOpen}>
      <Dialog.Portal>
        <Dialog.Overlay className="overlay" />
        <Dialog.Content className="dialog-content" aria-describedby={undefined}>
          <div className="dialog-head">
            <div style={{ flex: 1 }}>
              <Dialog.Title className="dialog-title">{t("shortcuts.title")}</Dialog.Title>
              <Dialog.Description className="dialog-desc">{t("shortcuts.note")}</Dialog.Description>
            </div>
          </div>
          <div className="dialog-body">
            <div className="search-wrap">
              <SearchIcon />
              <input className="input" placeholder={t("shortcuts.filter")} value={q} onChange={(e) => setQ(e.target.value)} aria-label={t("shortcuts.filter")} />
            </div>
            <table className="sc-table">
              <tbody>
                {rows.map(([action, keys]) => (
                  <tr key={action}>
                    <td>{action}</td>
                    <td>{keys}</td>
                  </tr>
                ))}
              </tbody>
            </table>
            {rows.length === 0 ? <p className="muted-note">{t("shortcuts.empty")}</p> : null}
          </div>
          <div className="dialog-foot">
            <Button onClick={() => setOpen(false)}>{t("common.close")}</Button>
          </div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
