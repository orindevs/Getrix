import "./lib/css";
import "./i18n";
import { StrictMode, useEffect } from "react";
import { createRoot } from "react-dom/client";
import { listen } from "@tauri-apps/api/event";
import { GetrixToaster } from "./components/GetrixToaster";
import { AddDownloadDialog } from "./components/AddDownloadDialog";
import { useStore } from "./lib/store";

// The standalone download dialog window (IDM-style): opened by the tray
// or deep links — the main window's Add download button uses the in-app
// modal instead. It carries its own store instance; navigation back into
// the main window happens over the dialog_navigate event (see
// AddDownloadDialog routeAway).
const params = new URLSearchParams(window.location.search);
const initialUrl = params.get("url") ?? undefined;
useStore.setState({ addDialog: initialUrl ? { initialUrl, deferProbe: true } : {} });

function DialogApp() {
  const initDialog = useStore((s) => s.initDialog);

  useEffect(() => {
    void initDialog();
  }, [initDialog]);

  // Clipboard captures refill the URL field while this window is already
  // open (a new copy); the main window only steals focus in that case.
  useEffect(() => {
    let cancelled = false;
    let unlisten: (() => void) | undefined;
    listen<{ url: string }>("add_dialog_url", (e) => {
      if (!cancelled) {
        useStore.setState({ addDialog: { initialUrl: e.payload.url, deferProbe: true } });
      }
    })
      .then((fn) => {
        if (cancelled) fn();
        else unlisten = fn;
      })
      .catch(() => { /* focus alone is enough if the listener fails */ });
    listen<{ url: string }>("clipboard_url_detected", (e) => {
      if (!cancelled) useStore.setState({ clipboardUrl: e.payload.url, clipboardDismissed: false });
    })
      .then((fn) => {
        if (cancelled) fn();
        else {
          const prev = unlisten;
          unlisten = prev ? () => { prev(); fn(); } : fn;
        }
      })
      .catch(() => { /* the Use it row is a convenience */ });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

  return (
    <>
      <AddDownloadDialog standalone />
      <GetrixToaster position="bottom-center" />
    </>
  );
}

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <DialogApp />
  </StrictMode>,
);

// Drop the inline HTML fallback once React has mounted (stays visible on
// module failure so a blank white window can never hide a load error).
requestAnimationFrame(() => document.getElementById("boot-note")?.remove());
