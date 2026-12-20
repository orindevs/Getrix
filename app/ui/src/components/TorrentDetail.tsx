import { useCallback, useEffect, useRef, useState } from "react";
import { formatBytes, formatSpeed } from "../lib/format";
import { useStore } from "../lib/store";
import { errText, getTransport } from "../lib/transport";
import { Button } from "./Button";
import { SpeedGraph } from "./SpeedGraph";
import { PieceMap, type PieceSnapshot } from "./PieceMap";

type Priority = "skip" | "normal" | "high";
type FileEntry = { index: number; path: string[]; length: number; downloaded: number; priority: Priority };
type Peer = { address: string; client: string | null; pieces_have: number | null; pieces_total: number; down_speed: number | null; up_speed: number | null };
type Tracker = { url: string; tier: number; enabled: boolean; status: string | null; seeders: number | null; leechers: number | null; last_announce_unix: number | null };

/** Detail tabs use live backend snapshots; unavailable data is not fabricated. */
export function TorrentDetail({ id, name, onBack }: { id: string; name: string; onBack: () => void }) {
  const [tab, setTab] = useState<"files" | "pieces" | "peers" | "trackers" | "speed">("files");
  const [pieces, setPieces] = useState<PieceSnapshot | null>(null);
  const [files, setFiles] = useState<FileEntry[]>([]);
  const [peers, setPeers] = useState<Peer[]>([]);
  const [trackers, setTrackers] = useState<Tracker[]>([]);
  const [loadStatus, setLoadStatus] = useState<"loading" | "ready" | "unavailable">("loading");
  const [loadError, setLoadError] = useState("");
  const [metadataMissing, setMetadataMissing] = useState(false);
  const [actionError, setActionError] = useState("");
  const [busy, setBusy] = useState(false);
  const actionInFlight = useRef(false);
  const refreshSequence = useRef(0);
  const activeTab = useRef(tab);
  activeTab.current = tab;
  const mounted = useRef(false);
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; ++refreshSequence.current; }; }, []);
  const [trackerUrl, setTrackerUrl] = useState("");
  const [downLimit, setDownLimit] = useState("");
  const [upLimit, setUpLimit] = useState("");
  const [history, setHistory] = useState<{ down: number[]; up: number[] }>({ down: [], up: [] });
  const row = useStore((s) => s.downloads.find((item) => item.id === id));
  const snapshotUnavailable = useStore((s) => s.snapshotUnavailable || s.snapshotListenerFailed);
  const disabled = busy || snapshotUnavailable || !row;
  const refresh = useCallback(async () => {
    if (!mounted.current || activeTab.current !== tab || actionInFlight.current) return;
    const sequence = ++refreshSequence.current;
    try {
      if (tab === "files") {
        const metadata = await getTransport().command<{ files: FileEntry[] } | null>("torrent_metadata", { id });
        if (metadata !== null && !Array.isArray(metadata.files)) throw new Error("File metadata was not returned");
        if (sequence !== refreshSequence.current || !mounted.current) return;
        setMetadataMissing(metadata === null); setFiles(metadata?.files ?? []);
      } else if (tab === "pieces") {
        const value = await getTransport().command<PieceSnapshot | null>("torrent_pieces", { id });
        if (sequence !== refreshSequence.current || !mounted.current) return;
        setPieces(value);
      } else if (tab === "peers") {
        const value = await getTransport().command<Peer[]>("torrent_peers", { id });
        if (!Array.isArray(value)) throw new Error("Peer information was not returned");
        if (sequence !== refreshSequence.current || !mounted.current) return;
        setPeers(value);
      } else if (tab === "trackers") {
        const value = await getTransport().command<Tracker[]>("torrent_trackers", { id });
        if (!Array.isArray(value)) throw new Error("Tracker information was not returned");
        if (sequence !== refreshSequence.current || !mounted.current) return;
        setTrackers(value);
      }
      if (sequence === refreshSequence.current && mounted.current) { setLoadError(""); setLoadStatus("ready"); }
    } catch (e) {
      if (sequence === refreshSequence.current && mounted.current) { setLoadError(errText(e)); setLoadStatus("unavailable"); }
    }
  }, [id, tab]);
  const latestRefresh = useRef(refresh);
  latestRefresh.current = refresh;
  useEffect(() => {
    let cancelled = false;
    let timer: number | undefined;
    setLoadStatus("loading"); setLoadError("");
    const poll = async () => {
      await refresh();
      if (!cancelled) timer = window.setTimeout(() => void poll(), 3000);
    };
    void poll();
    return () => { cancelled = true; if (timer !== undefined) window.clearTimeout(timer); ++refreshSequence.current; };
  }, [refresh]);
  useEffect(() => {
    if (tab !== "speed" || !row?.torrent) return;
    const { down_speed, up_speed } = row.torrent;
    setHistory((old) => ({
      down: [...old.down, down_speed].slice(-60),
      up: [...old.up, up_speed].slice(-60),
    }));
  }, [tab, row?.torrent]);
  const command = async (cmd: string, params: Record<string, unknown> = {}) => {
    const snapshot = useStore.getState();
    if (actionInFlight.current || snapshot.snapshotUnavailable || snapshot.snapshotListenerFailed || !snapshot.downloads.some((item) => item.id === id)) return;
    actionInFlight.current = true; ++refreshSequence.current; setBusy(true); setActionError("");
    try { await getTransport().command(cmd, { id, ...params }); }
    catch (e) { if (mounted.current) setActionError(`${errText(e)}. The action outcome may be unknown; refresh the details before retrying.`); }
    finally {
      actionInFlight.current = false;
      if (mounted.current) { setBusy(false); void latestRefresh.current(); }
    }
  };
  const updatePriority = (index: number, priority: Priority) => {
    const next = files.map((file) => file.index === index ? priority : file.priority);
    if (next.every((value) => value === "skip")) { setActionError("Select at least one file."); return; }
    void command("torrent_set_files", { priorities: next });
  };
  const applyLimits = () => {
    if (![downLimit, upLimit].every((value) => /^\d+$/.test(value) && Number(value) <= 1_000_000_000)) {
      setActionError("Limits must be between 0 and 1000000000 bytes per second."); return;
    }
    void command("torrent_set_limits", { download_bps: Number(downLimit), upload_bps: Number(upLimit) });
  };
  return <section className="torrent-panel" aria-label={`Torrent details for ${name}`}>
    <div className="torrent-panel-head"><div><Button type="button" onClick={onBack}>Back to torrents</Button><h2>{name}</h2><span>{row?.torrent?.state ?? row?.state ?? "Unknown"}</span></div><Button type="button" disabled={disabled} onClick={() => void command("torrent_recheck")}>Recheck</Button></div>
    <p className="torrent-stats"><span>{formatBytes(row?.downloaded)} / {formatBytes(row?.size)}</span><span>↓ {formatSpeed(row?.torrent?.down_speed)}</span><span>↑ {formatSpeed(row?.torrent?.up_speed)}</span><span>{row?.torrent?.peers ?? "—"} peers</span></p>
    <div role="tablist" aria-label="Torrent details" className="torrent-choice">{(["files", "pieces", "peers", "trackers", "speed"] as const).map((item) => <button type="button" key={item} role="tab" aria-selected={tab === item} onClick={() => setTab(item)}>{item.charAt(0).toUpperCase() + item.slice(1)}</button>)}</div>
    {snapshotUnavailable ? <p role="status">Download updates are unavailable; controls are disabled until they recover.</p> : !row ? <p role="status">This torrent is not in the loaded download snapshot. Its absence here does not prove removal; controls are disabled.</p> : null}
    {actionError ? <p role="alert">{actionError}</p> : null}
    {loadStatus === "loading" ? <p className="muted-note" role="status">Loading torrent details…</p> : null}
    {loadStatus === "unavailable" ? <p role="status">Torrent details could not be refreshed{loadError ? `: ${loadError}` : "."} Previously loaded information may be out of date. Retrying automatically.</p> : null}
    <div role="tabpanel" aria-label={tab}>
      {tab === "pieces" ? <PieceMap snapshot={pieces} /> : null}
      {tab === "files" && loadStatus === "ready" && metadataMissing ? <p className="muted-note">File metadata is not available yet.</p> : null}
      {tab === "files" ? <ul className="torrent-files">{files.map((file) => <li key={file.index}><span>{file.path.join(" / ")}</span><span>{formatBytes(file.downloaded)} / {formatBytes(file.length)} <select aria-label={`Priority for ${file.path.join(" / ")}`} disabled={disabled || loadStatus !== "ready" || metadataMissing} value={file.priority} onChange={(e) => updatePriority(file.index, e.target.value as Priority)}><option value="skip">Skip</option><option value="normal">Normal</option><option value="high">High</option></select></span></li>)}</ul> : null}
      {tab === "peers" ? <ul className="torrent-files">{peers.map((peer) => <li key={peer.address}><span>{peer.address} · {peer.client ?? "Unknown client"}</span><span className="torrent-stats"><span>{peer.pieces_have === null ? "Availability unknown" : `${peer.pieces_have} / ${peer.pieces_total} pieces`}</span><span>↓ {peer.down_speed === null ? "—" : formatSpeed(peer.down_speed)}</span><span>↑ {peer.up_speed === null ? "—" : formatSpeed(peer.up_speed)}</span></span></li>)}{peers.length === 0 && loadStatus === "ready" ? <li>No connected peers reported.</li> : null}</ul> : null}
      {tab === "trackers" ? <><ul className="torrent-files">{trackers.map((tracker) => <li key={tracker.url}><span>{tracker.url}<br /><small className="torrent-stats"><span>{tracker.status ?? "Not announced"}</span><span>Tier {tracker.tier}</span><span>{tracker.enabled ? "Enabled" : "Inactive"}</span><span>{tracker.seeders ?? "—"} seeds</span><span>{tracker.leechers ?? "—"} peers</span></small></span><Button type="button" size="sm" disabled={disabled || loadStatus !== "ready" || row?.state !== "paused"} onClick={() => void command("torrent_remove_tracker", { url: tracker.url })}>Remove</Button></li>)}</ul><div className="torrent-choice"><input className="input" aria-label="Tracker URL" value={trackerUrl} onChange={(e) => setTrackerUrl(e.target.value)} placeholder="https://tracker.example/announce" /><Button type="button" disabled={disabled || loadStatus !== "ready" || row?.state !== "paused" || !trackerUrl.trim()} onClick={() => void command("torrent_add_tracker", { url: trackerUrl.trim() })}>Add tracker</Button><Button type="button" disabled={disabled || loadStatus !== "ready"} onClick={() => void command("torrent_reannounce")}>Reannounce</Button></div><p className="muted-note">Pause before adding or removing trackers.</p></> : null}
      {tab === "speed" ? <><h3>Download</h3><SpeedGraph data={history.down} label="Torrent download speed" /><h3>Upload</h3><SpeedGraph data={history.up} label="Torrent upload speed" /><div className="torrent-choice"><label>Download limit (bytes/s)<input className="input" inputMode="numeric" placeholder="Enter a limit" value={downLimit} onChange={(e) => setDownLimit(e.target.value)} /></label><label>Upload limit (bytes/s)<input className="input" inputMode="numeric" placeholder="Enter a limit" value={upLimit} onChange={(e) => setUpLimit(e.target.value)} /></label><Button type="button" disabled={disabled} onClick={applyLimits}>Apply limits</Button></div><p className="muted-note">Existing limits are not displayed here. Enter both limits explicitly; 0 means unlimited. Applying replaces both limits.</p></> : null}
    </div>
  </section>;
}
