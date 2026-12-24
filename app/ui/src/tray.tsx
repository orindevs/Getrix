import "./lib/css";
import "./i18n";
import { BackendRequired } from "./components/BackendRequired";
import { StrictMode, useEffect, useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import { toast } from "sonner";
import { GetrixToaster } from "./components/GetrixToaster";
import { Button } from "./components/Button";
import { LogoMark } from "./components/Logo";
import { OpenIcon, PauseIcon, PlayIcon, PlusIcon } from "./components/icons";
import { formatBytes, formatSpeed, nameFromUrl } from "./lib/format";
import { errText, getTransport, isTauriRuntime } from "./lib/transport";
import type { DownloadRow } from "./lib/types";
import { useTranslation } from "react-i18next";

interface TrayRow extends DownloadRow {
  speedBps: number | null;
}

function Tray() {
  const { t: tr } = useTranslation();
  const [rows, setRows] = useState<TrayRow[]>([]);
  const [url, setUrl] = useState("");
  const [adding, setAdding] = useState(false);
  const addInFlight = useRef(false);
  const toggleInFlight = useRef(new Set<string>());
  const [busyRows, setBusyRows] = useState<string[]>([]);
  const [total, setTotal] = useState<number | null>(null);
  const [snapshotState, setSnapshotState] = useState<"loading" | "ready" | "unavailable">("loading");
  const listenerFailed = useRef(false);
  const tracks = useRef(new Map<string, { downloaded: number; t: number; state: DownloadRow["state"] }>());

  useEffect(() => {
    const t = getTransport();
    let cancelled = false;
    let receivedEvent = false;
    listenerFailed.current = false;
    const unsub = t.onSnapshot((raw) => {
      if (cancelled) return;
      receivedEvent = true;
      const now = Date.now();
      const adapted = raw.downloads.map((r) => {
        const prev = tracks.current.get(r.id);
        let speed: number | null = null;
        if (prev && (r.state === "downloading" || r.state === "probing")
          && (prev.state === "downloading" || prev.state === "probing")
          && now > prev.t && r.downloaded >= prev.downloaded) {
          speed = (r.downloaded - prev.downloaded) / ((now - prev.t) / 1000);
        }
        tracks.current.set(r.id, { downloaded: r.downloaded, t: now, state: r.state });
        return { ...r, speedBps: speed };
      });
      setRows(adapted);
      setTotal(raw.total);
      if (!listenerFailed.current) setSnapshotState("ready");
    }, () => { listenerFailed.current = true; setSnapshotState("unavailable"); });
    const unsubError = t.onSnapshotUnavailable(
      () => setSnapshotState("unavailable"),
      () => { listenerFailed.current = true; setSnapshotState("unavailable"); },
    );
    t.getSnapshot().then((raw) => {
      if (cancelled || receivedEvent) return;
      setRows(raw.downloads.map((r) => ({ ...r, speedBps: null })));
      setTotal(raw.total);
      if (!listenerFailed.current) setSnapshotState("ready");
    }).catch(() => { if (!cancelled && !receivedEvent) setSnapshotState("unavailable"); });
    return () => { cancelled = true; unsub(); unsubError(); };
  }, []);

  // Hide on blur / Escape (desktop shell only).
  useEffect(() => {
    if (!isTauriRuntime()) return;
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    import("@tauri-apps/api/window").then(async (m) => {
      const win = m.getCurrentWindow();
      const fn = await win.onFocusChanged(({ payload: focused }) => {
        if (!focused) void win.hide();
      });
      if (cancelled) fn();
      else unlisten = fn;
    }).catch(() => undefined);
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        import("@tauri-apps/api/window").then((m) => void m.getCurrentWindow().hide()).catch(() => undefined);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => {
      cancelled = true;
      unlisten?.();
      window.removeEventListener("keydown", onKey);
    };
  }, []);

  const t = getTransport();
  const active = rows.filter((r) => r.state === "downloading" || r.state === "probing" || r.state === "paused");
  const shown = active.slice(0, 5);
  const incomplete = total !== null && total > rows.length;
  const transferring = rows.filter((r) => r.state === "downloading" || r.state === "probing");
  const aggregate = total === null || total > rows.length || transferring.some((r) => r.speedBps === null)
    ? null : transferring.reduce((sum, r) => sum + (r.speedBps ?? 0), 0);

  const openMain = (id?: string) => {
    void t.showMainWindow(id).catch((e) => toast.error(errText(e)));
  };

  const toggle = async (r: TrayRow) => {
    if (snapshotState !== "ready" || toggleInFlight.current.has(r.id)) return;
    toggleInFlight.current.add(r.id); setBusyRows((ids) => [...ids, r.id]);
    try {
      await t.command(r.state === "paused" ? "resume" : "pause", { id: r.id });
    } catch (e) {
      toast.error("Download action could not be confirmed", { description: `${errText(e).replace(/\.$/, "")}. Its outcome may be unknown; check the download status before retrying.` });
    } finally {
      toggleInFlight.current.delete(r.id); setBusyRows((ids) => ids.filter((id) => id !== r.id));
    }
  };

  const add = async () => {
    if (addInFlight.current) return;
    const value = url.trim();
    try {
      const parsed = new URL(value);
      if ((parsed.protocol !== "http:" && parsed.protocol !== "https:") || !parsed.hostname || /\s/.test(value)) throw new Error("invalid");
    } catch {
      toast.error("Enter one valid HTTP or HTTPS link.");
      return;
    }
    addInFlight.current = true; setAdding(true);
    try {
      await t.command("add_download", { url: value });
      setUrl("");
      toast.success("Download request accepted", { description: "Check its current status in Getrix." });
    } catch (e) {
      toast.error("Download request could not be confirmed", { description: `${errText(e).replace(/\.$/, "")}. Its outcome may be unknown; check the list before retrying.` });
    } finally {
      addInFlight.current = false; setAdding(false);
    }
  };

  return (
    <div className="tray-window">
      <div className="tray-head">
        <LogoMark size={18} />
        <div style={{ flex: 1 }}>
          <div className="tray-speed">{snapshotState === "ready" ? formatSpeed(aggregate) : "—"}</div>
          <div className="tray-speed-label">Aggregate speed</div>
        </div>
        <Button size="sm" onClick={() => openMain()}>
          <OpenIcon width={16} height={16} /> Open Getrix
        </Button>
      </div>

      <div className="tray-rows">
        {snapshotState === "ready" && incomplete ? <div className="tray-empty" role="status">Only part of the download list is loaded.</div> : null}
        {snapshotState === "ready" && active.length > shown.length ? <div className="tray-empty">Showing {shown.length} of {active.length} loaded active or paused downloads.</div> : null}
        {snapshotState !== "ready" ? (
          <div className="tray-empty" role="status">{snapshotState === "loading" ? "Loading downloads…" : "Download data unavailable. Open Getrix for details."}</div>
        ) : shown.length === 0 ? (
          <div className="tray-empty">{incomplete ? "No active or paused downloads in the loaded items." : "No active or paused downloads."}</div>
        ) : (
          shown.map((r) => {
            const progress = r.size !== null && r.size > 0 ? Math.min(1, Math.max(0, r.downloaded / r.size)) : null;
            return (
              <div className="tray-row" key={r.id}>
                <button type="button" className="tray-row-open" onClick={() => openMain(r.id)} aria-label={`Open ${r.filename ?? nameFromUrl(r.url)} in Getrix`}>
                  <span style={{ flex: 1, minWidth: 0 }}>
                    <span className="t-name">{r.filename ?? nameFromUrl(r.url)}</span>
                    <span className="t-meta">
                      {r.state === "paused" ? tr("rowmenu.state_paused") : `${formatSpeed(r.speedBps)} · ${formatBytes(r.downloaded)} / ${formatBytes(r.size)}`}
                    </span>
                  </span>
                </button>
                <div className="progress" role="progressbar" aria-label={`Progress for ${r.filename ?? nameFromUrl(r.url)}`} aria-valuenow={progress === null ? undefined : Math.round(progress * 100)} aria-valuemin={0} aria-valuemax={100}>
                  {progress !== null ? <div className={`progress-fill ${r.state === "paused" ? "is-paused" : ""}`} style={{ transform: `scaleX(${progress})` }} /> : null}
                </div>
                <button
                  type="button"
                  className="btn btn-sm btn-ghost press"
                  aria-label={`${r.state === "paused" ? tr("common.resume") : tr("common.pause")} ${r.filename ?? nameFromUrl(r.url)}`}
                  disabled={busyRows.includes(r.id)}
                  onClick={() => void toggle(r)}
                >
                  {r.state === "paused" ? <PlayIcon width={16} height={16} /> : <PauseIcon width={16} height={16} />}
                </button>
              </div>
            );
          })
        )}
      </div>

      <div className="tray-add">
        <input
          className="input mono"
          placeholder="Paste a link…"
          aria-label={tr("add.links")}
          value={url}
          disabled={adding}
          onChange={(e) => setUrl(e.target.value)}
          onKeyDown={(e) => { if (e.key === "Enter") void add(); }}
        />
        <Button variant="primary" loading={adding} disabled={!url.trim()} onClick={() => void add()} aria-label={tr("toolbar.add_download")}>
          <PlusIcon width={16} height={16} />
        </Button>
      </div>
      <GetrixToaster position="bottom-right" />
    </div>
  );
}

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    {isTauriRuntime() ? <Tray /> : <BackendRequired />}
  </StrictMode>,
);
