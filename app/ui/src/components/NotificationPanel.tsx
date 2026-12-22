import { useEffect } from "react";
import { clearNotifications, markAllRead, relativeTime, useNotifications } from "../lib/notifications";
import { lockScroll } from "../lib/scrollLock";
import { AlertIcon, BellIcon, CheckIcon, DownloadIcon, TrashIcon } from "./icons";

const KIND_ICON = {
  update: DownloadIcon, ytdlp: DownloadIcon, completed: CheckIcon,
  failed: AlertIcon, info: BellIcon,
} as const;

/** Bell panel: local notifications only (update checks, yt-dlp,
 *  download results). No server push. */
export function NotificationPanel({ onClose, mobile = false }: {
  onClose: () => void; mobile?: boolean;
}) {
  const { items, unread } = useNotifications();
  useEffect(() => lockScroll(), []);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => { if (e.key === "Escape") onClose(); };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);
  return (
    <div className={mobile ? "m-notif-backdrop" : "notif-backdrop"} role="presentation"
      onClick={onClose}>
      <section className={mobile ? "m-notif-panel" : "notif-panel"} role="dialog"
        aria-modal="true" aria-label="Notifications"
        onClick={(e) => e.stopPropagation()}>
        <header className="notif-head">
          <h2>Notifications{unread > 0 ? ` (${unread} new)` : ""}</h2>
          <div className="notif-actions">
            {items.length > 0 && (
              <>
                <button type="button" onClick={markAllRead}>Mark all read</button>
                <button type="button" aria-label="Clear all notifications"
                  onClick={clearNotifications}><TrashIcon width={16} height={16} /></button>
              </>
            )}
            <button type="button" onClick={onClose}>Close</button>
          </div>
        </header>
        {items.length === 0 ? (
          <div className="notif-empty">
            <BellIcon width={28} height={28} />
            <p>No notifications yet</p>
            <p className="notif-sub">App updates, media-tool updates and finished
              downloads will appear here. Getrix checks on open and once a day —
              no account or server needed.</p>
          </div>
        ) : (
          <ul className="notif-list">
            {items.map((n) => {
              const Icon = KIND_ICON[n.kind];
              return (
                <li key={n.id} className={n.read ? "notif-item" : "notif-item notif-unread"}>
                  <span className="notif-icon"><Icon width={18} height={18} /></span>
                  <div className="notif-text">
                    <p className="notif-title">{n.title}</p>
                    {n.body && <p className="notif-sub">{n.body}</p>}
                    <p className="notif-time">{relativeTime(n.at)}</p>
                  </div>
                  {!n.read && <span className="notif-dot" aria-label="Unread" />}
                </li>
              );
            })}
          </ul>
        )}
      </section>
    </div>
  );
}
