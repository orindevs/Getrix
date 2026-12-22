// Settings > Updates: media tools — yt-dlp version + self-update controls.
//
// Full flavor: yt-dlp auto-updates in the background on app open (
// SHA-256 verified against the publisher's sums before install, the
// previous copy kept for rollback). This panel shows the honest
// status, a manual check, the auto-update toggle and rollback.
// Play flavor: yt-dlp is pinned in the AAB — no update controls are
// offered and the backend refuses network installs regardless; the
// panel only explains that it updates with the app.
import { useCallback, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { pushNotification } from "../../lib/notifications";
import { toast } from "sonner";
import { IS_PLAY_SAFE } from "../../lib/platform";
import { errText, isTauriRuntime } from "../../lib/transport";
import { plainErrorLine } from "../../lib/plainError";
import { SettingsSkeleton } from "./Skeleton";

export type YtDlpStatus = {
  available?: boolean;
  selfUpdateAllowed?: boolean;
  pinned?: boolean;
  activeVersion?: string | null;
  bundledVersion?: string | null;
  previousVersion?: string | null;
  autoUpdate?: boolean;
  updating?: boolean;
  lastCheckAt?: number;
  lastError?: string | null;
};

function formatChecked(ms: number | undefined): string | null {
  if (!ms) return null;
  const mins = Math.max(0, Math.round((Date.now() - ms) / 60_000));
  if (mins < 1) return "checked just now";
  if (mins < 60) return `checked ${mins} min ago`;
  const hours = Math.round(mins / 60);
  if (hours < 24) return `checked ${hours} h ago`;
  return `checked ${Math.round(hours / 24)} d ago`;
}

export function MediaToolsPanel() {
  const [status, setStatus] = useState<YtDlpStatus | null>(null);
  const [busy, setBusy] = useState<"update" | "rollback" | null>(null);

  const refresh = useCallback(async () => {
    if (!isTauriRuntime()) return;
    try {
      const st = await invoke<YtDlpStatus>("android_ytdlp_status");
      if (st && typeof st === "object") {
        setStatus(st);
        // Auto-update on open lands here: surface it in the bell panel.
        if (st.activeVersion) {
          const seen = localStorage.getItem("getrix-ytdlp-seen");
          if (seen && seen !== st.activeVersion) {
            pushNotification("ytdlp", `yt-dlp updated to ${st.activeVersion}`,
              "Media tools updated automatically.", `ytdlp:${st.activeVersion}`);
          }
          localStorage.setItem("getrix-ytdlp-seen", st.activeVersion);
        }
      }
    } catch {
      setStatus(null);
    }
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const run = async (kind: "update" | "rollback") => {
    setBusy(kind);
    try {
      const before = status?.activeVersion ?? null;
      const st = await invoke<YtDlpStatus>(
        kind === "update" ? "android_ytdlp_update" : "android_ytdlp_rollback",
      );
      if (st && typeof st === "object") {
        setStatus(st);
        if (st.lastError) {
          toast.error(plainErrorLine(st.lastError, "Couldn't update the media tools"));
        } else if (kind === "update") {
          toast.success(
            st.activeVersion && st.activeVersion !== before
              ? `yt-dlp updated to ${st.activeVersion}`
              : "yt-dlp is up to date",
          );
        } else {
          toast.success(
            st.activeVersion
              ? `yt-dlp rolled back to ${st.activeVersion}`
              : "yt-dlp rolled back",
          );
        }
      }
    } catch (e) {
      toast.error(errText(e));
      void refresh();
    } finally {
      setBusy(null);
    }
  };

  const toggleAuto = async () => {
    if (!status || IS_PLAY_SAFE) return;
    const next = !status.autoUpdate;
    setStatus({ ...status, autoUpdate: next });
    try {
      const st = await invoke<YtDlpStatus>("android_ytdlp_set_auto_update", {
        enabled: next,
      });
      if (st && typeof st === "object") setStatus(st);
    } catch (e) {
      setStatus({ ...status, autoUpdate: !next });
      toast.error(errText(e));
    }
  };

  const pinned = IS_PLAY_SAFE || status?.pinned === true;
  const checked = formatChecked(status?.lastCheckAt);
  const versionLine = !isTauriRuntime()
    ? "Available in the Android app."
    : status === null
      ? "Loading…"
      : status.available === false
        ? "Unavailable in this build."
        : [
            status.activeVersion
              ? `yt-dlp ${status.activeVersion}`
              : "yt-dlp version unknown",
            pinned
              ? "pinned in this build — updates arrive with app updates"
              : status.bundledVersion &&
                  status.activeVersion !== status.bundledVersion
                ? `updated in-app (bundled ${status.bundledVersion})`
                : "bundled copy",
            checked,
          ]
            .filter(Boolean)
            .join(" · ");

  return (
    <section className="m-panel" data-category="updates">
      <h2 className="m-panel-title">Media tools</h2>
      {status === null && isTauriRuntime()
        ? <SettingsSkeleton label="Loading media tools status" rows={2} />
        : <p className="m-note">{versionLine}</p>}
      {!pinned && status?.available !== false && isTauriRuntime() && (
        <>
          <div className="m-setting-row">
            <div>
              <p>Auto-update yt-dlp</p>
              <p className="m-note">
                Checks silently on every app open. Downloads are verified
                against the publisher's SHA-256 checksum before
                installing, and the previous version is kept so you
                can roll back.
              </p>
            </div>
            <button
              type="button"
              className={status?.autoUpdate ? "m-switch m-switch-on" : "m-switch"}
              role="switch"
              aria-checked={Boolean(status?.autoUpdate)}
              aria-label="Auto-update yt-dlp"
              disabled={status === null || busy !== null}
              onClick={() => void toggleAuto()}
            >
              <span />
            </button>
          </div>
          <div className="m-btn-row">
            <button
              type="button"
              className="m-btn m-btn-small"
              disabled={busy !== null}
              onClick={() => void run("update")}
            >
              {busy === "update" ? "Checking…" : "Check for update"}
            </button>
            {status?.previousVersion ? (
              <button
                type="button"
                className="m-btn m-btn-small"
                disabled={busy !== null}
                onClick={() => void run("rollback")}
              >
                {busy === "rollback"
                  ? "Rolling back…"
                  : `Roll back to ${status.previousVersion}`}
              </button>
            ) : null}
          </div>
        </>
      )}
      {status?.lastError && busy === null ? (
        <p className="m-note" role="status">
          Last update check failed: {plainErrorLine(status.lastError, "Couldn't update the media tools")} The current
          version keeps working.
        </p>
      ) : null}
    </section>
  );
}
