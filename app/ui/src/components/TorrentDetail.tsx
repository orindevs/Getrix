import { useCallback, useEffect, useRef, useState } from "react";
import { formatBytes, formatSpeed } from "../lib/format";
import { useStore } from "../lib/store";
import { errText, getTransport } from "../lib/transport";
import { Button } from "./Button";
import { SpeedGraph } from "./SpeedGraph";
import { PieceMap, type PieceSnapshot } from "./PieceMap";

type Priority = "skip" | "normal" | "high";
type FileEntry = { index: number; path: string[]; length: number; downloaded: number; priority: Priority };
type SubtitleEntry = { index: number; filename: string; url: string; builtin_track: boolean };
type PlayResponse = {
  url: string; file_index: number; filename: string; kind: "video" | "audio"; builtin_supported: boolean;
  length: number; downloaded: number; complete: boolean; subtitles: SubtitleEntry[];
  launched: boolean; launched_player: string | null; launch_error: string | null;
};
// Mirrors dm-torrent::streaming::classify (backend re-validates).
const PLAYABLE = /\.(mp4|m4v|mkv|webm|mov|avi|mpg|mpeg|ts|m2ts|wmv|flv|ogv|3gp|mp3|m4a|aac|flac|ogg|oga|opus|wav|wma)$/i;
const BUILTIN = /\.(mp4|m4v|webm|mov|mp3|m4a|aac|flac|ogg|oga|opus|wav)$/i;
const playable = (file: FileEntry) => PLAYABLE.test(file.path[file.path.length - 1] ?? "");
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
  const [playing, setPlaying] = useState<PlayResponse | null>(null);
  const [buffering, setBuffering] = useState(false);
  const [playerError, setPlayerError] = useState("");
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
    catch (e) { if (mounted.current) setActionError(`${errText(e).replace(/\.$/, "")}. The action outcome may be unknown; refresh the details before retrying.`); }
    finally {
      actionInFlight.current = false;
      if (mounted.current) { setBusy(false); void latestRefresh.current(); }
    }
  };
  // Play before the download finishes: the backend raises the
  // file's priority, switches to sequential downloading, resumes
  // the torrent if needed and returns a loopback stream URL.
  const play = async (file: FileEntry, player: "builtin" | "external") => {
    if (actionInFlight.current || disabled) return;
    actionInFlight.current = true; setBusy(true); setActionError(""); setPlayerError("");
    try {
      const result = await getTransport().command<PlayResponse>("torrent_play", { id, file_index: file.index, player });
      if (!mounted.current) return;
      if (player === "external" && result.launched) {
        setPlaying(null);
        setActionError("");
        return;
      }
      // Built-in playback, or external launch failed: show the
      // player panel so the stream URL / fallback stays reachable.
      setPlaying(result);
      setBuffering(!result.complete);
      if (result.launch_error) setActionError(result.launch_error);
    } catch (e) {
      if (mounted.current) setActionError(errText(e));
    } finally {
      actionInFlight.current = false;
      if (mounted.current) { setBusy(false); void latestRefresh.current(); }
    }
  };
  const stopPlaying = () => {
    setPlaying(null); setBuffering(false); setPlayerError("");
    void getTransport().command("torrent_stream_stop", { id }).catch(() => undefined);
  };
  const copyStreamUrl = async () => {
    if (!playing) return;
    try { await navigator.clipboard.writeText(playing.url); setActionError("Stream URL copied. Paste it into VLC, mpv or another player on this computer."); }
    catch { setActionError("Copying failed. The stream URL is only valid on this computer while Getrix is running."); }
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
    {playing ? <div className="media-preview torrent-player" role="region" aria-label={`Playing ${playing.filename}`}>
      <div className="torrent-player-head">
        <span className="media-row-title" title={playing.filename}>{playing.filename}</span>
        <span className="muted-note">{playing.complete ? "Downloaded" : `Streaming while downloading · ${formatBytes(playing.downloaded)} / ${formatBytes(playing.length)}`}</span>
        <Button type="button" size="sm" onClick={stopPlaying}>Stop</Button>
      </div>
      {playing.builtin_supported ? (playing.kind === "audio"
        ? <audio key={playing.url} controls autoPlay src={playing.url} style={{ width: "100%" }}
            onWaiting={() => setBuffering(true)} onPlaying={() => setBuffering(false)} onCanPlay={() => setBuffering(false)}
            onError={() => { setBuffering(false); setPlayerError("The built-in player could not play this file. Try VLC/mpv instead."); }} />
        : <video key={playing.url} controls autoPlay src={playing.url} className="torrent-player-video"
            onWaiting={() => setBuffering(true)} onPlaying={() => setBuffering(false)} onCanPlay={() => setBuffering(false)}
            onError={() => { setBuffering(false); setPlayerError("The built-in player could not play this file (container or codec). Try VLC/mpv instead."); }}>
            {playing.subtitles.filter((sub) => sub.builtin_track).map((sub, i) =>
              <track key={sub.index} kind="subtitles" src={sub.url} label={sub.filename} default={i === 0} />)}
          </video>) : <p className="muted-note">This format needs an external player (VLC or mpv) — the built-in player cannot decode it.</p>}
      {buffering && !playerError ? <p role="status" className="muted-note">Buffering… Getrix is downloading the next pieces in play order. Seeking ahead waits for that part to arrive.</p> : null}
      {playerError ? <p role="alert">{playerError}</p> : null}
      {playing.subtitles.length > 0 ? <p className="muted-note">Subtitles found: {playing.subtitles.map((sub) => sub.filename).join(", ")}{playing.builtin_supported ? " (attached above when the format allows)" : " (sent to the external player)"}</p> : null}
      <div className="torrent-choice">
        <Button type="button" size="sm" disabled={disabled} onClick={() => void play({ index: playing.file_index, path: [playing.filename], length: playing.length, downloaded: playing.downloaded, priority: "high" }, "external")}>Open in VLC / mpv</Button>
        <Button type="button" size="sm" onClick={() => void copyStreamUrl()}>Copy stream URL</Button>
      </div>
    </div> : null}
    <div role="tablist" aria-label="Torrent details" className="torrent-choice">{(["files", "pieces", "peers", "trackers", "speed"] as const).map((item) => <button type="button" key={item} role="tab" aria-selected={tab === item} onClick={() => setTab(item)}>{item.charAt(0).toUpperCase() + item.slice(1)}</button>)}</div>
    {snapshotUnavailable ? <p role="status">Download updates are unavailable; controls are disabled until they recover.</p> : !row ? <p role="status">This torrent is not in the loaded download snapshot. Its absence here does not prove removal; controls are disabled.</p> : null}
    {actionError ? <p role="alert">{actionError}</p> : null}
    {loadStatus === "loading" ? <p className="muted-note" role="status">Loading torrent details…</p> : null}
    {loadStatus === "unavailable" ? <p role="status">Torrent details could not be refreshed{loadError ? `: ${loadError}` : "."} Previously loaded information may be out of date. Retrying automatically.</p> : null}
    <div role="tabpanel" aria-label={tab}>
      {tab === "pieces" ? <PieceMap snapshot={pieces} /> : null}
      {tab === "files" && loadStatus === "ready" && metadataMissing ? <p className="muted-note">File metadata is not available yet.</p> : null}
      {tab === "files" ? <ul className="torrent-files">{files.map((file) => <li key={file.index}><span>{file.path.join(" / ")}</span><span className="torrent-file-actions">{formatBytes(file.downloaded)} / {formatBytes(file.length)}
        {playable(file) ? <Button type="button" size="sm" variant="primary" disabled={disabled || loadStatus !== "ready"} aria-label={`Play ${file.path.join(" / ")} while downloading`} onClick={() => void play(file, BUILTIN.test(file.path[file.path.length - 1] ?? "") ? "builtin" : "external")}>▶ Play</Button> : null}
        {playable(file) ? <Button type="button" size="sm" disabled={disabled || loadStatus !== "ready"} aria-label={`Play ${file.path.join(" / ")} in VLC or mpv`} onClick={() => void play(file, "external")}>VLC / mpv</Button> : null}
        <select aria-label={`Priority for ${file.path.join(" / ")}`} disabled={disabled || loadStatus !== "ready" || metadataMissing} value={file.priority} onChange={(e) => updatePriority(file.index, e.target.value as Priority)}><option value="skip">Skip</option><option value="normal">Normal</option><option value="high">High</option></select></span></li>)}</ul> : null}
      {tab === "peers" ? <ul className="torrent-files">{peers.map((peer) => <li key={peer.address}><span>{peer.address} · {peer.client ?? "Unknown client"}</span><span className="torrent-stats"><span>{peer.pieces_have === null ? "Availability unknown" : `${peer.pieces_have} / ${peer.pieces_total} pieces`}</span><span>↓ {peer.down_speed === null ? "—" : formatSpeed(peer.down_speed)}</span><span>↑ {peer.up_speed === null ? "—" : formatSpeed(peer.up_speed)}</span></span></li>)}{peers.length === 0 && loadStatus === "ready" ? <li>No connected peers reported.</li> : null}</ul> : null}
      {tab === "trackers" ? <><ul className="torrent-files">{trackers.map((tracker) => <li key={tracker.url}><span>{tracker.url}<br /><small className="torrent-stats"><span>{tracker.status ?? "Not announced"}</span><span>Tier {tracker.tier}</span><span>{tracker.enabled ? "Enabled" : "Inactive"}</span><span>{tracker.seeders ?? "—"} seeds</span><span>{tracker.leechers ?? "—"} peers</span></small></span><Button type="button" size="sm" disabled={disabled || loadStatus !== "ready" || row?.state !== "paused"} onClick={() => void command("torrent_remove_tracker", { url: tracker.url })}>Remove</Button></li>)}</ul><div className="torrent-choice"><input className="input" aria-label="Tracker URL" value={trackerUrl} onChange={(e) => setTrackerUrl(e.target.value)} placeholder="https://tracker.example/announce" /><Button type="button" disabled={disabled || loadStatus !== "ready" || row?.state !== "paused" || !trackerUrl.trim()} onClick={() => void command("torrent_add_tracker", { url: trackerUrl.trim() })}>Add tracker</Button><Button type="button" disabled={disabled || loadStatus !== "ready"} onClick={() => void command("torrent_reannounce")}>Reannounce</Button></div><p className="muted-note">Pause before adding or removing trackers.</p></> : null}
      {tab === "speed" ? <><h3>Download</h3><SpeedGraph data={history.down} label="Torrent download speed" /><h3>Upload</h3><SpeedGraph data={history.up} label="Torrent upload speed" /><div className="torrent-choice"><label>Download limit (bytes/s)<input className="input" inputMode="numeric" placeholder="Enter a limit" value={downLimit} onChange={(e) => setDownLimit(e.target.value)} /></label><label>Upload limit (bytes/s)<input className="input" inputMode="numeric" placeholder="Enter a limit" value={upLimit} onChange={(e) => setUpLimit(e.target.value)} /></label><Button type="button" disabled={disabled} onClick={applyLimits}>Apply limits</Button></div><p className="muted-note">Existing limits are not displayed here. Enter both limits explicitly; 0 means unlimited. Applying replaces both limits.</p></> : null}
    </div>
  </section>;
}
