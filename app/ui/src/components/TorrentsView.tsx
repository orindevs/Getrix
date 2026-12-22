import { useCallback, useEffect, useRef, useState, type Dispatch, type SetStateAction, type DragEvent, type FormEvent, type ReactNode } from "react";
import { create } from "zustand";
import { toast } from "sonner";
import { formatBytes, formatSpeed } from "../lib/format";
import { useStore } from "../lib/store";
import { errText, getTransport } from "../lib/transport";
import { Button } from "./Button";
import { TorrentDetail } from "./TorrentDetail";
import { FileTypeIcon } from "./FileTypeIcon";
import { EmptyIllustration } from "./EmptyState";

type TorrentPreview = {
  kind: "magnet" | "metainfo";
  infohash_v1: string;
  metadata_available: boolean;
  name?: string;
  total_size?: string;
  file_count?: number;
  files_truncated?: boolean;
  files?: PreviewFile[];
};
type FilePriority = "skip" | "normal" | "high";
type PreviewFile = { index: number; path: string[]; length: string };
type FileNode = { folders: Map<string, FileNode>; files: { file: PreviewFile; position: number }[] };

// Drafts belong to this window session, not to the mounted navigation view.
// This store is deliberately not persisted: magnets and torrent files may be sensitive.
type TorrentDraft = {
  source: "magnet" | "file"; magnet: string; file: File | null;
  folder: string; queue: string; startPaused: boolean; sequential: boolean;
  preview: TorrentPreview | null; priorities: FilePriority[]; error: string; busy: boolean;
};
const useTorrentDraft = create<TorrentDraft>()(() => ({
  source: "magnet", magnet: "", file: null, folder: "", queue: "", startPaused: false,
  sequential: false, preview: null, priorities: [], error: "", busy: false,
}));
function useDraftField<K extends keyof TorrentDraft>(key: K): [TorrentDraft[K], Dispatch<SetStateAction<TorrentDraft[K]>>] {
  const value = useTorrentDraft((state) => state[key]);
  const update = useCallback((next: SetStateAction<TorrentDraft[K]>) => {
    useTorrentDraft.setState((state) => ({ [key]: typeof next === "function" ? (next as (old: TorrentDraft[K]) => TorrentDraft[K])(state[key]) : next }) as Pick<TorrentDraft, K>);
  }, [key]);
  return [value, update];
}

function TorrentFileTree({ files, priorities, busy, onChange }: {
  files: PreviewFile[]; priorities: FilePriority[]; busy: boolean;
  onChange: (position: number, priority: FilePriority) => void;
}) {
  const root: FileNode = { folders: new Map(), files: [] };
  files.forEach((file, position) => {
    let parent = root;
    for (const part of file.path.slice(0, -1)) {
      if (!parent.folders.has(part)) parent.folders.set(part, { folders: new Map(), files: [] });
      parent = parent.folders.get(part)!;
    }
    parent.files.push({ file, position });
  });
  const renderNode = (node: FileNode): ReactNode => <ul className="torrent-files">
    {Array.from(node.folders, ([name, child]) => <li key={`dir:${name}`} style={{ display: "block" }}><details open><summary>{name}</summary>{renderNode(child)}</details></li>)}
    {node.files.map(({ file, position }) => <li key={`file:${file.index}`}>
      {priorities.length > 0 ? <label className="torrent-file-select"><input type="checkbox" checked={priorities[position] !== "skip"} disabled={busy} aria-label={`Include ${file.path.join(" / ")}`} onChange={(e) => onChange(position, e.target.checked ? "normal" : "skip")} /><span className="torrent-path">{file.path.at(-1)}</span></label> : <span className="torrent-path">{file.path.at(-1)}</span>}
      <span className="torrent-file-options"><span className="mono">{byteLabel(file.length)}</span>{priorities.length > 0 ? <select aria-label={`Priority for ${file.path.join(" / ")}`} value={priorities[position] === "skip" ? "normal" : priorities[position]} disabled={busy || priorities[position] === "skip"} onChange={(e) => onChange(position, e.target.value as FilePriority)}><option value="normal">Normal</option><option value="high">High</option></select> : null}</span>
    </li>)}
  </ul>;
  return <div aria-label="Torrent files">{renderNode(root)}</div>;
}
const MAX_FILE_BYTES = 512 * 1024;
function byteLabel(decimal: string): string {
  const n = Number(decimal);
  return Number.isSafeInteger(n) ? formatBytes(n) : `${decimal} B`;
}
async function fileToBase64(file: File): Promise<string> {
  const data = new Uint8Array(await file.arrayBuffer());
  let binary = "";
  for (let i = 0; i < data.length; i += 16_384) binary += String.fromCharCode(...data.subarray(i, i + 16_384));
  return btoa(binary);
}

/** Initial torrent controls; the full detail view remains pending. */
export function TorrentsView() {
  const [addOpen, setAddOpen] = useState(false);
  const [detail, setDetail] = useState<{ id: string; name: string } | null>(null);
  const dialogRef = useRef<HTMLDialogElement>(null);
  useEffect(() => { if (addOpen && dialogRef.current && !dialogRef.current.open) dialogRef.current.showModal(); }, [addOpen]);
  const [source, setSource] = useDraftField("source");
  const [magnet, setMagnet] = useDraftField("magnet");
  const [file, setFile] = useDraftField("file");
  const [busy, setBusy] = useDraftField("busy");
  const mounted = useRef(false);
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, []);
  const actionIds = useRef(new Set<string>());
  const [busyIds, setBusyIds] = useState<string[]>([]);
  const [preview, setPreview] = useDraftField("preview");
  const [priorities, setPriorities] = useDraftField("priorities");
  const [error, setError] = useDraftField("error");
  const [folder, setFolder] = useDraftField("folder");
  const [queue, setQueue] = useDraftField("queue");
  const [startPaused, setStartPaused] = useDraftField("startPaused");
  const [sequential, setSequential] = useDraftField("sequential");
  const downloads = useStore((s) => s.downloads);
  const total = useStore((s) => s.total);
  const snapshotUnavailable = useStore((s) => s.snapshotUnavailable);
  const snapshotListenerFailed = useStore((s) => s.snapshotListenerFailed);
  const queues = useStore((s) => s.queues);
  const defaultFolder = useStore((s) => s.settings?.default_save_path ?? "");
  const askConfirm = useStore((s) => s.askConfirm);
  const removeDownloads = useStore((s) => s.remove);
  const externalTorrent = useStore((s) => s.externalTorrent);
  const clearExternalTorrent = useStore((s) => s.clearExternalTorrent);
  const hasDraft = magnet.length > 0 || file !== null || folder.length > 0 || queue !== "" || startPaused || sequential;
  const loadExternal = useCallback(() => {
    if (!externalTorrent || addOpen || useTorrentDraft.getState().busy) return;
    if (externalTorrent.kind === "magnet") { setSource("magnet"); setMagnet(externalTorrent.url); setFile(null); }
    else { setSource("file"); setMagnet(""); setFile(new File([new Uint8Array(externalTorrent.bytes)], externalTorrent.name, { type: "application/x-bittorrent" })); }
    setFolder(""); setQueue(""); setStartPaused(false); setSequential(false);
    setPreview(null); setPriorities([]); setError(""); setDetail(null); setAddOpen(true); clearExternalTorrent();
  }, [externalTorrent, addOpen, clearExternalTorrent, setSource, setMagnet, setFile, setFolder, setQueue, setStartPaused, setSequential, setPreview, setPriorities, setError]);
  useEffect(() => {
    if (!externalTorrent || addOpen || busy) return;
    if (hasDraft) { setDetail(null); return; }
    loadExternal();
  }, [externalTorrent, addOpen, busy, hasDraft, loadExternal]);
  const reset = () => { setError(""); setPreview(null); setPriorities([]); };
  const showPreview = (next: TorrentPreview) => {
    setPreview(next);
    setPriorities(next.metadata_available && !next.files_truncated && next.files && next.files.length === next.file_count
      ? next.files.map(() => "normal") : []);
  };
  const choose = (next: File | null) => { setFile(next); reset(); };
  const onDrop = (event: DragEvent<HTMLDivElement>) => {
    event.preventDefault();
    if (!busy && event.dataTransfer.files.length === 1) choose(event.dataTransfer.files[0] ?? null);
    else if (!busy) { reset(); setError("Drop one .torrent file at a time."); }
  };
  const inspect = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (useTorrentDraft.getState().busy) return;
    reset();
    if (source === "file" && (!file || file.size > MAX_FILE_BYTES)) {
      setError(file ? "This preview supports torrent files up to 512 KiB." : "Choose a .torrent file."); return;
    }
    if (source === "magnet" && !magnet.trim()) { setError("Enter a magnet link."); return; }
    setBusy(true);
    try {
      const payload = source === "magnet" ? { magnet: magnet.trim() } : { metainfo_base64: await fileToBase64(file!) };
      showPreview(await getTransport().command<TorrentPreview>("torrent_inspect", payload));
    } catch (e) { setError(errText(e)); }
    finally { setBusy(false); }
  };
  const resolveMagnet = async () => {
    if (useTorrentDraft.getState().busy || !magnet.trim()) return;
    setError(""); setBusy(true);
    try { showPreview(await getTransport().command<TorrentPreview>("torrent_resolve_magnet", { magnet: magnet.trim() })); }
    catch (e) { setError(errText(e)); }
    finally { setBusy(false); }
  };
  const start = async () => {
    if (useTorrentDraft.getState().busy) return;
    setError("");
    if (source === "file" && (!file || file.size > MAX_FILE_BYTES)) { setError(file ? "Torrent files must be 512 KiB or smaller." : "Choose a .torrent file."); return; }
    if (source === "magnet" && !magnet.trim()) { setError("Enter a magnet link."); return; }
    if (priorities.length > 0 && priorities.every((p) => p === "skip")) { setError("Select at least one file."); return; }
    setBusy(true);
    try {
      const params: Record<string, unknown> = source === "magnet" ? { magnet: magnet.trim() } : { metainfo_base64: await fileToBase64(file!) };
      if (folder !== "") params.save_path = folder;
      if (queue) params.queue_id = queue;
      if (startPaused) params.torrent_start_paused = true;
      if (sequential) params.torrent_sequential = true;
      if (priorities.length > 0) params.torrent_file_priorities = priorities;
      await getTransport().command(source === "magnet" ? "torrent_add_magnet" : "torrent_add_file", params);
      setMagnet(""); setFile(null); setPreview(null); setPriorities([]);
      setFolder(""); setQueue(""); setStartPaused(false); setSequential(false);
      dialogRef.current?.close();
      toast.success("Torrent added to downloads. Check its current status in the list.");
    } catch (e) {
      const message = `${errText(e).replace(/\.$/, "")}. The request outcome may be unknown; check the download list before retrying.`;
      setError(message);
      if (!mounted.current) toast.error("Torrent request could not be confirmed", { description: message });
    }
    finally { setBusy(false); }
  };
  const runAction = async (cmd: string, id: string) => {
    const state = useStore.getState();
    if (state.snapshotUnavailable || state.snapshotListenerFailed || actionIds.current.has(id)) return;
    actionIds.current.add(id); setBusyIds((ids) => [...ids, id]);
    try { await (cmd === "resume" ? state.resume(id) : state.pause(id)); }
    catch (e) {
      toast.error("Torrent action could not be confirmed", { description: errText(e) });
    } finally {
      actionIds.current.delete(id); setBusyIds((ids) => ids.filter((value) => value !== id));
    }
  };
  const remove = (id: string, deleteFiles: boolean) => {
    askConfirm({ title: deleteFiles ? "Remove torrent and delete files?" : "Remove torrent?",
      body: deleteFiles ? "File cleanup is best effort and files may remain. This cannot be undone." : "The torrent will be removed from the list; its files will stay on disk. This cannot be undone.",
      confirmLabel: deleteFiles ? "Delete files" : "Remove", danger: deleteFiles,
      onConfirm: () => { void removeDownloads([id], deleteFiles).catch((e) => toast.error(errText(e))); },
    });
  };
  const torrents = downloads.filter((row) => row.source === "torrent");
  const incomplete = total > downloads.length;
  const stale = snapshotUnavailable || snapshotListenerFailed;
  if (detail) return <div className="list-view torrent-view"><TorrentDetail id={detail.id} name={detail.name} onBack={() => setDetail(null)} /></div>;
  return (
    <div className="list-view torrent-view">
      <div className="torrent-view-head">
        <div><h1 className="set-title">Torrents</h1><p className="set-sub">Your added torrents. New ones are added from Add Download.</p></div>
      </div>
      {externalTorrent && (hasDraft || busy) && !addOpen ? <div className="torrent-notice" role="status"><strong>Incoming torrent waiting</strong><span>{busy ? "Wait for the current torrent request to settle before reviewing another input." : "Your existing torrent draft is still available. Reviewing the incoming torrent will discard this draft."}</span><Button size="sm" onClick={() => setAddOpen(true)}>Open draft</Button><Button size="sm" disabled={busy} onClick={loadExternal}>Discard draft and review incoming</Button></div> : null}
      {error && hasDraft && !addOpen ? <div className="torrent-notice" role="status"><strong>Torrent draft needs attention</strong><span>The draft is kept in this window. Open it to review the error.</span><Button size="sm" onClick={() => setAddOpen(true)}>Open draft</Button></div> : null}
      <div className="torrent-notice" role="note"><strong>Peer privacy</strong><span>Peers and trackers can see your IP address. Inspecting does not connect; fetching magnet files or starting a torrent does. Payload starts follow queue limits and start schedules; magnet metadata may connect before scheduling. Seeding occupies a queue slot until paused or removed.</span></div>
      {addOpen ? <dialog className="torrent-add-dialog" ref={dialogRef} aria-labelledby="add-torrent-title" onClose={() => setAddOpen(false)} onCancel={(event) => { if (busy) event.preventDefault(); }}>
        <div className="torrent-view-head"><h2 id="add-torrent-title">Add torrent</h2><Button type="button" disabled={busy} onClick={() => dialogRef.current?.close()}>Close</Button></div>
      <div className="torrent-layout">
        <section className="torrent-panel" aria-labelledby="torrent-source-heading">
          <div className="torrent-panel-head"><div><h2 id="torrent-source-heading">Inspect torrent</h2></div></div>
          <form onSubmit={(e) => void inspect(e)}>
            <fieldset disabled={busy} className="torrent-fieldset">
              <legend className="field-label">Source type</legend>
              <div className="torrent-choice">
                <label><input type="radio" name="torrent-source" checked={source === "magnet"} onChange={() => { setSource("magnet"); reset(); }} /> Magnet link</label>
                <label><input type="radio" name="torrent-source" checked={source === "file"} onChange={() => { setSource("file"); reset(); }} /> Torrent file</label>
              </div>
              {source === "magnet" ? <div className="field"><label className="field-label" htmlFor="torrent-magnet">Magnet link</label><textarea id="torrent-magnet" className="input torrent-magnet" maxLength={65536} value={magnet} placeholder="magnet:?xt=urn:btih:…" onChange={(e) => { setMagnet(e.target.value); reset(); }} /></div> :
                <div className="torrent-drop" onDragOver={(e) => e.preventDefault()} onDrop={onDrop}>
                  <label className="field-label" htmlFor="torrent-file">Choose a .torrent file or drop one here</label>
                  <input id="torrent-file" type="file" accept=".torrent,application/x-bittorrent" onChange={(e) => choose(e.target.files?.[0] ?? null)} />
                  <span className="muted-note">Preview limit: 512 KiB</span>{file ? <span className="torrent-filename">{file.name}</span> : null}
                </div>}
            </fieldset>
            <div className="field"><label className="field-label" htmlFor="torrent-folder">Save folder</label><input id="torrent-folder" className="input" value={folder} disabled={busy} onChange={(e) => setFolder(e.target.value)} placeholder={defaultFolder || "Default download folder"} /><span className="muted-note">A new child folder is created for each torrent.</span></div>
            <div className="field"><label className="field-label" htmlFor="torrent-queue">Queue</label><select id="torrent-queue" className="input" value={queue} disabled={busy} onChange={(e) => setQueue(e.target.value)}><option value="">Default queue</option>{queues.map((q) => <option key={q.id} value={q.id}>{q.name}</option>)}</select></div>
            <div className="torrent-choice"><label><input type="checkbox" checked={startPaused} disabled={busy} onChange={(e) => setStartPaused(e.target.checked)} /> Start paused</label><label><input type="checkbox" checked={sequential} disabled={busy} onChange={(e) => setSequential(e.target.checked)} /> Prefer sequential pieces</label></div>
            <p className="muted-note">Sequential mode is a request preference, not a guaranteed completion order.</p>
            {error ? <p className="torrent-error" role="alert">{error}</p> : null}
            <div className="torrent-action"><Button type="submit" loading={busy}>Inspect source</Button><Button type="button" variant="primary" loading={busy} onClick={() => void start()}>Download</Button></div>
          </form>
        </section>
        <section className="torrent-panel" aria-labelledby="torrent-preview-heading" aria-live="polite">
          <div className="torrent-panel-head"><div><h2 id="torrent-preview-heading">Source preview</h2></div></div>
          {busy && !preview ? (
            <div className="skel-stack" aria-busy="true" aria-label="Loading torrent preview" style={{ padding: "16px 20px" }}>
              <div className="skel" style={{ width: "48%", height: 14 }} />
              <div className="skel" style={{ width: "78%" }} />
              <div className="skel" style={{ width: "64%" }} />
              <div className="skel" style={{ width: "70%", height: 3 }} />
            </div>
          ) : !preview ? <div className="torrent-empty"><EmptyIllustration variant="torrent" /><strong>Nothing to inspect yet</strong><span>Enter a magnet link or choose a torrent file to see its details here.</span></div> : <div className="torrent-result">
            <div className="torrent-result-top"><span className="torrent-kind">{preview.kind === "magnet" ? "Magnet link" : "Torrent file"}</span><strong>{preview.name ?? "Magnet identified"}</strong></div>
            <dl className="torrent-facts"><div><dt>Infohash (v1)</dt><dd className="mono torrent-hash">{preview.infohash_v1}</dd></div>{preview.total_size !== undefined ? <div><dt>Total size</dt><dd className="mono">{byteLabel(preview.total_size)}</dd></div> : null}{preview.file_count !== undefined ? <div><dt>Files</dt><dd className="mono">{preview.file_count}</dd></div> : null}</dl>
            {preview.metadata_available ? <><h3 className="torrent-files-title">Files</h3>{priorities.length > 0 ? <div className="torrent-choice"><Button type="button" size="sm" disabled={busy} onClick={() => setPriorities((old) => old.map(() => "normal"))}>Select all</Button><Button type="button" size="sm" disabled={busy} onClick={() => setPriorities((old) => old.map(() => "skip"))}>Select none</Button></div> : null}<TorrentFileTree files={preview.files ?? []} priorities={priorities} busy={busy} onChange={(position, priority) => setPriorities((old) => old.map((p, n) => n === position ? priority : p))} />{preview.files_truncated || priorities.length === 0 ? <p className="muted-note">Preview truncated; not all files are shown. Selection is unavailable; downloading selects all files.</p> : <p className="muted-note">Skipped files may still be allocated, and shared pieces can write into them.</p>}</> : busy ? (
              <div className="skel-stack" aria-busy="true" aria-label="Loading torrent files" style={{ padding: "8px 0" }}>
                <div className="skel" style={{ width: "58%", height: 14 }} />
                <div className="skel" style={{ width: "82%" }} />
                <div className="skel" style={{ width: "70%" }} />
                <div className="skel" style={{ width: "76%", height: 3 }} />
              </div>
            ) : <><p className="torrent-metadata-note">File details require metadata from peers, which is not fetched in preview mode.</p><Button type="button" disabled={busy} onClick={() => void resolveMagnet()}>Fetch magnet files</Button><p className="muted-note">This contacts peers and trackers, exposes your IP and may take up to a minute.</p></>}
          </div>}
        </section>
      </div>
      </dialog> : null}
      <section className="torrent-panel torrent-jobs" aria-labelledby="torrent-jobs-heading">
        <div className="torrent-panel-head"><h2 id="torrent-jobs-heading">Your torrents</h2></div>
        {stale ? <p className="muted-note" role="status">Download updates are unavailable; the loaded torrent list may be out of date.</p> : null}
        {incomplete ? <p className="muted-note">Only torrents in the loaded portion of downloads are shown.</p> : null}
        {torrents.length === 0 ? (
          <div className="empty-state empty-state--filter">
            <EmptyIllustration variant="torrent" />
            <div className="es-title">{stale || incomplete ? "No torrents in the loaded data" : "No torrents yet"}</div>
            <p className="es-text">Add a magnet link or .torrent file and it will appear here at download-row density.</p>
            <div className="es-actions"><Button variant="primary" onClick={() => setAddOpen(true)}>Add torrent</Button></div>
          </div>
        ) : <ul className="torrent-files torrent-job-list">{torrents.map((row) => <li key={row.id} className="job-card">
          <FileTypeIcon name={row.name} source="torrent" />
          <div className="torrent-job-info name-stack">
            <div className="name-line"><span className="name" title={row.name}>{row.name}</span></div>
            <div className="sub-line"><span className="sub-text">{row.torrent?.state === "seeding" ? "Seeding" : row.state === "paused" ? "Paused" : row.torrent?.state === "checking" ? "Checking" : row.state} · {formatBytes(row.downloaded)} of {formatBytes(row.size)}{row.progress !== null ? ` · ${Math.round(row.progress * 100)}%` : ""} · ↓ {formatSpeed(row.torrent?.down_speed)} · ↑ {formatSpeed(row.torrent?.up_speed)} · {row.torrent?.peers ?? "—"} peers</span></div>
            <div className="progress row-progress" role="progressbar" aria-valuenow={row.progress === null ? undefined : Math.round(row.progress * 100)} aria-valuemin={0} aria-valuemax={100} aria-label={`Progress for ${row.name}`}>{row.progress !== null ? <div className={`progress-fill ${row.state === "paused" ? "is-paused" : row.state === "completed" ? "is-completed" : row.state === "failed" ? "is-failed" : ""}`} style={{ transform: `scaleX(${row.progress})` }} /> : null}</div>
          </div>
          <div className="torrent-job-actions"><Button size="sm" onClick={() => setDetail({ id: row.id, name: row.name })}>Details</Button><Button size="sm" variant={row.state === "paused" ? "primary" : "secondary"} disabled={stale || busyIds.includes(row.id)} onClick={() => void runAction(row.state === "paused" ? "resume" : "pause", row.id)}>{row.state === "paused" ? "Resume" : "Pause"}</Button><Button size="sm" disabled={stale || busyIds.includes(row.id)} onClick={() => remove(row.id, false)}>Remove</Button><Button size="sm" disabled={stale || busyIds.includes(row.id)} onClick={() => remove(row.id, true)}>Delete files</Button></div>
        </li>)}</ul>}
      </section>
    </div>
  );
}
