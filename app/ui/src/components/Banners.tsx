import { useEffect, useState, type ReactNode } from "react";
import { useStore } from "../lib/store";
import { Button } from "./Button";
import { useTranslation } from "react-i18next";

/** Height reveal via grid-template-rows (docs/08 Banner). */
function AnimatedBanner({ show, children }: { show: boolean; children: ReactNode }) {
  const [open, setOpen] = useState(false);
  useEffect(() => {
    if (!show) { setOpen(false); return; }
    const id = window.requestAnimationFrame(() => setOpen(true));
    return () => window.cancelAnimationFrame(id);
  }, [show]);
  if (!show) return null;
  return (
    <div className={`banner-wrap ${open ? "open" : ""}`}>
      <div className="banner-inner">{children}</div>
    </div>
  );
}

export function Banners() {
  const { t } = useTranslation();
  const pendingDeepLinks = useStore((s) => s.pendingDeepLinks);
  const addDialog = useStore((s) => s.addDialog);
  const reviewPendingDeepLink = useStore((s) => s.reviewPendingDeepLink);
  const pendingExternalTorrents = useStore((s) => s.pendingExternalTorrents);
  const externalTorrent = useStore((s) => s.externalTorrent);
  const view = useStore((s) => s.view);
  const detailId = useStore((s) => s.detailId);
  const reviewPendingExternalTorrent = useStore((s) => s.reviewPendingExternalTorrent);
  const interrupted = useStore((s) => s.interrupted);
  const recoveryDismissed = useStore((s) => s.recoveryDismissed);
  const dismissRecovery = useStore((s) => s.dismissRecovery);
  const ready = useStore((s) => s.ready);
  const snapshotUnavailable = useStore((s) => s.snapshotUnavailable);
  const snapshotListenerFailed = useStore((s) => s.snapshotListenerFailed);
  const eventListenerFailures = useStore((s) => s.eventListenerFailures);
  const trayNavigationStatus = useStore((s) => s.trayNavigationStatus);
  const selectionSyncStatus = useStore((s) => s.selectionSyncStatus);
  const selectedId = useStore((s) => s.selectedId);
  const setSelected = useStore((s) => s.setSelected);
  const refreshSnapshot = useStore((s) => s.refreshSnapshot);
  const listsStatus = useStore((s) => s.listsStatus);
  const uiSettingsUnavailable = useStore((s) => s.uiSettingsUnavailable);
  const settingsStatus = useStore((s) => s.settingsStatus);
  const refreshBackendSettings = useStore((s) => s.refreshBackendSettings);
  const refreshLists = useStore((s) => s.refreshLists);
  const setView = useStore((s) => s.setView);
  const setSidebarFilter = useStore((s) => s.setSidebarFilter);

  const showRecovery = ready && interrupted > 0 && !recoveryDismissed;

  return (
    <>
      {snapshotUnavailable || snapshotListenerFailed ? (
        <div className="banner" role="alert">
          <span className="b-text">{t("banner.updates_unavailable")}{snapshotListenerFailed ? t("banner.restart_reconnect") : ""}</span>
          {!snapshotListenerFailed ? <span className="b-actions"><Button size="sm" onClick={() => void refreshSnapshot()}>{t("common.retry")}</Button></span> : null}
        </div>
      ) : null}
      {selectionSyncStatus === "unavailable" ? <div className="banner" role="alert"><span className="b-text">The selected download could not be synchronized. Its segment information may be unavailable or out of date; the request may have been applied.</span><span className="b-actions"><Button size="sm" onClick={() => setSelected(selectedId)}>{t("common.retry")}</Button></span></div> : null}
      {eventListenerFailures.length > 0 ? <div className="banner" role="alert"><span className="b-text">Unable to receive {eventListenerFailures.join(", ")}. Restart Getrix to retry listener registration; download data may still update separately.</span></div> : null}
      {trayNavigationStatus !== "ready" ? <div className="banner" role="alert"><span className="b-text">{trayNavigationStatus === "retrying" ? "Tray navigation could not be read; retrying. Check the open download before repeating a tray selection." : "Tray navigation listening is unavailable. Restart Getrix to retry."}</span></div> : null}
      {uiSettingsUnavailable ? (
        <div className="banner" role="alert"><span className="b-text">{t("banner.prefs_unavailable")}</span></div>
      ) : null}
      {settingsStatus === "unavailable" ? (
        <div className="banner" role="alert">
          <span className="b-text">{t("banner.settings_unavailable")}</span>
          <span className="b-actions"><Button size="sm" onClick={() => void refreshBackendSettings()}>{t("common.retry")}</Button></span>
        </div>
      ) : null}
      {listsStatus === "unavailable" ? (
        <div className="banner" role="alert">
          <span className="b-text">{t("banner.lists_unavailable")}</span>
          <span className="b-actions"><Button size="sm" onClick={() => void refreshLists()}>{t("common.retry")}</Button></span>
        </div>
      ) : listsStatus === "loading" ? (
        <div className="banner" role="status"><span className="b-text">{t("banner.lists_refreshing")}</span></div>
      ) : null}
      {pendingDeepLinks.length > 0 ? (
        <div className="banner" role="status">
          <span className="b-text">{pendingDeepLinks.length === 1 ? t("banner.deep_links_waiting", { count: pendingDeepLinks.length }) : t("banner.deep_links_waiting_plural", { count: pendingDeepLinks.length })}</span>
          <span className="b-actions"><Button size="sm" disabled={addDialog !== null} onClick={reviewPendingDeepLink}>{t("banner.review_next")}</Button></span>
        </div>
      ) : null}
      {externalTorrent && (view !== "torrents" || detailId !== null) ? (
        <div className="banner" role="status">
          <span className="b-text">{t("banner.torrent_waiting")}</span>
          <span className="b-actions"><Button size="sm" disabled={addDialog !== null} onClick={() => setView("torrents")}>{t("banner.continue_review")}</Button></span>
        </div>
      ) : null}
      {pendingExternalTorrents.length > 0 ? (
        <div className="banner" role="status">
          <span className="b-text">{pendingExternalTorrents.length === 1 ? t("banner.torrents_waiting", { count: pendingExternalTorrents.length }) : t("banner.torrents_waiting_plural", { count: pendingExternalTorrents.length })}</span>
          <span className="b-actions"><Button size="sm" disabled={addDialog !== null || externalTorrent !== null} onClick={reviewPendingExternalTorrent}>{t("banner.review_next_torrent")}</Button></span>
        </div>
      ) : null}
      <AnimatedBanner show={showRecovery}>
        <div className="banner" role="status">
          <span className="b-text">
            {interrupted === 1 ? t("banner.recovery_active", { count: interrupted }) : t("banner.recovery_active_plural", { count: interrupted })}
          </span>
          <span className="b-actions">
            <Button size="sm" onClick={() => { setView("downloads"); setSidebarFilter({ kind: "all" }); dismissRecovery(); }}>{t("common.review")}</Button>
            <Button size="sm" variant="ghost" onClick={dismissRecovery}>{t("common.dismiss")}</Button>
          </span>
        </div>
      </AnimatedBanner>
    </>
  );
}
