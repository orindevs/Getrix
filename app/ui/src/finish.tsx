import "./lib/css";
import "./i18n";
import { StrictMode, useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { toast } from "sonner";
import { GetrixToaster } from "./components/GetrixToaster";
import { Button } from "./components/Button";
import { CheckIcon, FolderIcon, OpenIcon, XIcon } from "./components/icons";
import { errText, isTauriRuntime } from "./lib/transport";
import { useTranslation } from "react-i18next";

interface FinishPayload {
  names: string[];
  ids: string[];
  count: number;
}

function parseInitial(): FinishPayload | null {
  try {
    const raw = new URLSearchParams(window.location.search).get("d");
    if (!raw) return null;
    const parsed = JSON.parse(raw) as FinishPayload;
    if (!Array.isArray(parsed.names) || !Array.isArray(parsed.ids)) return null;
    return parsed;
  } catch {
    return null;
  }
}

// The separate, IDM-style "Download complete" dialog in our theming:
// always-on-top, bottom-right, Open / Open folder / Show in Getrix.
function FinishApp() {
  const { t } = useTranslation();
  const [payload, setPayload] = useState<FinishPayload | null>(parseInitial);

  useEffect(() => {
    let cancelled = false;
    let unlisten: (() => void) | undefined;
    listen<FinishPayload>("finish_dialog_show", (e) => {
      if (!cancelled) setPayload(e.payload);
    })
      .then((fn) => {
        if (cancelled) fn();
        else unlisten = fn;
      })
      .catch(() => { /* later batches keep the current card */ });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

  if (!payload || payload.count === 0) return null;

  const close = () => {
    if (isTauriRuntime()) void getCurrentWindow().close();
  };
  const single = payload.count === 1 && payload.ids[0] ? payload.ids[0] : null;
  const summary = payload.names.slice(0, 3).join(", ") + (payload.count > 3 ? ` +${payload.count - 3} more` : "");

  const openFile = () => {
    if (!single) return;
    void invoke("open_file", { id: single }).catch((e) => toast.error(errText(e)));
  };
  const reveal = () => {
    if (!single) return;
    void invoke("reveal_in_folder", { id: single }).catch((e) => toast.error(errText(e)));
  };
  const showInApp = () => {
    void invoke("show_main_window", { id: null })
      .then(close)
      .catch((e) => toast.error(errText(e)));
  };

  return (
    <div className="finish">
      <div className="finish-head" data-tauri-drag-region>
        <span className="finish-title" data-tauri-drag-region>Download complete</span>
        <button type="button" className="dlg-close" aria-label="Close" onClick={close}>
          <XIcon width={16} height={16} />
        </button>
      </div>
      <div className="finish-body">
        <span className="finish-badge" aria-hidden="true">
          <CheckIcon width={18} height={18} />
        </span>
        <span className="finish-names" title={payload.names.join("\n")}>{summary}</span>
        <span className="finish-sub">
          {single ? t("finish.saved_one") : t("finish.saved_many", { count: payload.count })}
        </span>
      </div>
      <div className="finish-foot">
        {single ? (
          <>
            <Button variant="primary" onClick={openFile}>
              <OpenIcon width={16} height={16} /> {t("common.open")}
            </Button>
            <Button onClick={reveal}>
              <FolderIcon width={16} height={16} /> {t("finish.open_folder")}
            </Button>
          </>
        ) : (
          <Button variant="primary" onClick={showInApp}>{t("finish.show_in_getrix")}</Button>
        )}
        <Button variant="ghost" onClick={close}>{t("common.close")}</Button>
      </div>
      <GetrixToaster position="bottom-center" />
    </div>
  );
}

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <FinishApp />
  </StrictMode>,
);

// Drop the inline HTML fallback once React has mounted (stays visible on
// module failure so a blank white window can never hide a load error).
requestAnimationFrame(() => document.getElementById("boot-note")?.remove());
