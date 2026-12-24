import { useEffect, useMemo, useRef, useState } from "react";
import { toast } from "sonner";
import { clockTime, dateTime, formatBytes, formatEta, formatSpeed, hostOf, orDash } from "../lib/format";
import { plainError } from "../lib/plainError";
import { getTransport, errText, isDeveloperDetail } from "../lib/transport";
import { useStore } from "../lib/store";
import { headerNames } from "../lib/headerPrivacy";
import { privateUrlSummary } from "../lib/urlPrivacy";
import { shortcutBlocked } from "../lib/keyboard";
import type { SegmentRow, ViewDownload } from "../lib/types";
import { Button } from "./Button";
import { SegmentLanes } from "./SegmentLanes";
import { SpeedGraph } from "./SpeedGraph";
import { DlRow, ruleMatches } from "./DetailsPanel";
import { stateLabel } from "./RowMenu";
import { ChevronRightIcon, CopyIcon } from "./icons";

/**
 * Download detail screen (docs/04 §7.11): full-window view at
 * `#/download/:id`. Keyboard: 1–7 switch tabs, Space pauses/resumes,
 * Esc / Alt+Left goes back: none of these animate (panels render
 * instantly; only split pins animate, per spec).
 */
const TABS = [
  { id: "overview", label: "Overview" },
  { id: "connections", label: "Connections" },
  { id: "speed", label: "Speed" },
  { id: "headers", label: "Headers" },
  { id: "log", label: "Log" },
  { id: "media", label: "Media" },
  { id: "rules", label: "Rules" },
] as const;
type TabId = (typeof TABS)[number]["id"];

interface SplitEntry {
  t: number;
  text: string;
}

const EMPTY_LOGS: never[] = [];

// A suggestion, not a claim that this destination is available.
function copyFilename(name: string): string {
  const dot = name.lastIndexOf(".");
  return dot > 0 ? `${name.slice(0, dot)} (copy)${name.slice(dot)}` : `${name} (copy)`;
}

export function DownloadDetailView({ id }: { id: string }) {
  const download = useStore((s) => s.downloads.find((d) => d.id === id));
  const allSegments = useStore((s) => s.segments);
  const segments = useMemo(() => allSegments.filter((segment) => segment.download_id === id), [allSegments, id]);
  const logs = useStore((s) => s.logs[id] ?? EMPTY_LOGS);
  const history = useStore((s) => s.selectedSpeedHistory);
  const queues = useStore((s) => s.queues);
  const categories = useStore((s) => s.categories);
  const rules = useStore((s) => s.rules);
  const pause = useStore((s) => s.pause);
  const resume = useStore((s) => s.resume);
  const cancel = useStore((s) => s.cancel);
  const setSelected = useStore((s) => s.setSelected);
  const closeDownload = useStore((s) => s.closeDownload);
  const askConfirm = useStore((s) => s.askConfirm);
  const openAdd = useStore((s) => s.openAdd);

  const [tab, setTab] = useState<TabId>("overview");
  const [laneSpeeds, setLaneSpeeds] = useState<Map<number, number>>(new Map());
  const [splitLog, setSplitLog] = useState<SplitEntry[]>([]);
  const prevLanes = useRef<{ at: number; lanes: SegmentRow[] }>({ at: 0, lanes: [] });
  const lanesMounted = useRef(false);

  // Snapshot segments follow the selection: point them at this download.
  useEffect(() => {
    setSelected(id);
  }, [id, setSelected]);

  // Per-lane speeds (delta of downloaded between snapshots) + split log.
  useEffect(() => {
    const now = Date.now();
    const prev = prevLanes.current;
    if (lanesMounted.current && prev.lanes.length > 0 && now > prev.at) {
      const dt = (now - prev.at) / 1000;
      const prevByIdx = new Map(prev.lanes.map((l) => [l.idx, l]));
      const speeds = new Map<number, number>();
      for (const lane of segments) {
        const p = prevByIdx.get(lane.idx);
        if (p) speeds.set(lane.idx, Math.max(0, (lane.downloaded - p.downloaded) / dt));
      }
      setLaneSpeeds(speeds);
      const prevIdx = new Set(prev.lanes.map((l) => l.idx));
      const fresh = segments.filter((l) => !prevIdx.has(l.idx) && l.start > 0);
      if (fresh.length > 0) {
        const entries = fresh.map((l) => ({
          t: now,
          text: `lane ${l.idx} appeared at ${formatBytes(l.start)}`,
        }));
        setSplitLog((log) => [...log, ...entries].slice(-100));
      }
    }
    lanesMounted.current = true;
    prevLanes.current = { at: now, lanes: segments };
  }, [segments]);

  const isActive = download?.state === "downloading" || download?.state === "probing";
  const isPaused = download?.state === "paused";
  const isFailed = download?.state === "failed";
  const isCompleted = download?.state === "completed";

  // Keyboard: 1–7 tabs, Space pause/resume, Esc back. No animation.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (shortcutBlocked(e)) return;
      const target = e.target as HTMLElement | null;
      if (target?.closest("input, textarea, select, [contenteditable]")) return;
      if (e.key === "Escape" || (e.altKey && e.key === "ArrowLeft")) {
        e.preventDefault();
        closeDownload();
        return;
      }
      if (/^[1-7]$/.test(e.key) && !e.altKey && !e.ctrlKey && !e.metaKey) {
        const next = TABS[Number(e.key) - 1];
        if (next) setTab(next.id);
        return;
      }
      if (e.key === " " && !e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey && !target?.closest("button, a")) {
        e.preventDefault();
        if (!download) return;
        if (download.state === "downloading" || download.state === "probing") {
          void pause(id).catch((err) => toast.error(errText(err)));
        } else if (download.state === "paused" || download.state === "failed") {
          void resume(id).catch((err) => toast.error(errText(err)));
        }
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [id, download?.state, pause, resume, closeDownload]);

  if (!download) {
    return (
      <div className="detail">
        <p className="muted-note">This download is not in the current snapshot. It may have been removed, not loaded, or updates may be unavailable.</p>
        <div>
          <Button onClick={closeDownload}>All downloads</Button>
        </div>
      </div>
    );
  }

  const etaParts = (() => {
    const eta = formatEta(download.etaSeconds);
    const [value, unit] = eta.split(" ");
    return { value: value ?? "unknown", unit };
  })();

  const speedParts = isActive ? formatSpeed(download.speedBps).split(" ") : ["—"];
  const run = (fn: () => Promise<unknown>) => () => fn().catch((e) => toast.error(errText(e)));
  const t = getTransport();

  const redownload = () => {
    if (/^https?:\/\//i.test(download.url)) {
      openAdd(download.url, {
        reDownload: true,
        initialSavePath: download.save_path,
        initialFilename: download.filename ? copyFilename(download.filename) : "",
      });
    } else {
      // The add dialog only accepts HTTP(S); retain the existing path for other sources.
      void t.command("add_download", { url: download.url, save_path: download.save_path })
        .then(() => { toast.success("Download request added"); closeDownload(); })
        .catch((e) => toast.error(errText(e)));
    }
  };

  return (
    <div className="detail" aria-label="Download details">
      <button type="button" className="btn-ghost detail-crumb" onClick={closeDownload}>
        All downloads <ChevronRightIcon width={16} height={16} />
      </button>

      <div className="detail-head">
        <div style={{ minWidth: 0 }}>
          <div className="detail-title" title={download.name}>{download.name}</div>
          <div className="detail-sub">
            {hostOf(download.final_url ?? download.url)} · {stateLabel(download)}
          </div>
        </div>
        <div className="detail-actions">
          {isActive ? (
            <Button onClick={run(() => pause(id))}>Pause</Button>
          ) : isFailed ? (
            <Button variant="primary" onClick={run(() => resume(id))}>Retry</Button>
          ) : isPaused ? (
            <Button variant="primary" onClick={run(() => resume(id))}>Resume</Button>
          ) : null}
          {!isCompleted && download.state !== "cancelled" ? (
            <Button variant="danger" onClick={run(() => cancel(id))}>Cancel</Button>
          ) : null}
          <Button onClick={run(() => t.revealInFolder(id))}>Open folder</Button>
          {!isActive ? <Button onClick={() => askConfirm({
            title: "Add another download?",
            body: /^https?:\/\//i.test(download.url)
              ? "The existing entry is kept. Continue to choose a filename and folder; the server may be contacted to inspect the source. Headers and other settings are not copied."
              : "This adds a new request using the same source and destination folder, and keeps the existing entry. Settings may differ, and an existing file can cause the request to fail. The server may be contacted.",
            confirmLabel: "Continue",
            onConfirm: redownload,
          })}>Re-download</Button> : null}
        </div>
      </div>

      {isFailed && download.error ? (
        <div className="detail-error" role="alert">
          <span>
            <strong>{plainError(download.error).title}.</strong>{" "}
            {plainError(download.error).detail}
            {isDeveloperDetail() && plainError(download.error).technical ? (
              <span className="muted-note"> ({plainError(download.error).technical})</span>
            ) : null}
          </span>
          <Button size="sm" variant="primary" onClick={run(() => resume(id))}>Retry</Button>
        </div>
      ) : null}

      {isCompleted ? (
        <div className="detail-actions">
          <Button variant="primary" onClick={run(() => t.openFile(id))}>Open</Button>
          <Button onClick={run(() => t.revealInFolder(id))}>Show folder</Button>
        </div>
      ) : null}

      <div className="detail-figures" aria-label="Download figures">
        <Figure label="Received" value={`${formatBytes(download.downloaded)}${download.size ? ` of ${formatBytes(download.size)}` : ""}`} unit={download.progress === null ? undefined : `${Math.round(download.progress * 100)}%`} />
        <Figure label="Speed" value={speedParts[0] ?? "—"} unit={speedParts[1]} />
        <Figure label="Left" value={isActive ? etaParts.value : "unknown"} unit={isActive ? etaParts.unit : undefined} />
        <Figure label={segments.length > 0 ? "Segment lanes" : "Configured connections"} value={orDash(segments.length > 0 ? segments.length : download.connections)} />
      </div>

      <div>
        <div className="tabs-list" role="tablist" aria-label="Download sections">
          {TABS.map((tb, i) => (
            <button
              key={tb.id}
              type="button"
              role="tab"
              aria-selected={tab === tb.id}
              className="tabs-trigger"
              data-state={tab === tb.id ? "active" : "inactive"}
              onClick={() => setTab(tb.id)}
            >
              {tb.label} <span className="muted-note">{i + 1}</span>
            </button>
          ))}
        </div>

        <div className="detail-panel" role="tabpanel">
          {tab === "overview" ? <OverviewTab download={download} /> : null}
          {tab === "connections" ? (
            <ConnectionsTab download={download} segments={segments} laneSpeeds={laneSpeeds} splitLog={splitLog} />
          ) : null}
          {tab === "speed" ? <SpeedTab history={history} /> : null}
          {tab === "headers" ? <HeadersTab download={download} /> : null}
          {tab === "log" ? <LogTab logs={logs} /> : null}
          {tab === "media" ? <MediaTab /> : null}
          {tab === "rules" ? (
            <RulesTab download={download} queues={queues} categories={categories} rules={rules} />
          ) : null}
        </div>
      </div>
    </div>
  );
}

function Figure({ label, value, unit }: { label: string; value: string; unit?: string }) {
  return (
    <div>
      <div className="stat-label">{label}</div>
      <div className="stat-value">
        {value}
        {unit ? <span className="stat-unit">{unit}</span> : null}
      </div>
    </div>
  );
}

function OverviewTab({ download }: { download: ViewDownload }) {
  const copy = async (text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      toast.success("Full URL copied", { description: "It may contain private information." });
    } catch (e) {
      toast.error(errText(e));
    }
  };
  return (
    <dl className="dl">
      <DlRow label="Status" value={stateLabel(download)} plain />
      <div className="dl-row">
        <dt>URL</dt>
        <dd>
          {privateUrlSummary(download.url)}{" "}
          <button type="button" className="btn-ghost btn-sm" onClick={() => void copy(download.url)} aria-label="Copy full URL (may contain secrets)" title="Copy full URL (may contain secrets)">
            <CopyIcon width={16} height={16} />
          </button>
        </dd>
      </div>
      {download.final_url && download.final_url !== download.url ? (
        <DlRow label="Final URL" value={privateUrlSummary(download.final_url)} />
      ) : null}
      <DlRow label="Save path" value={orDash(download.save_path)} />
      <DlRow label="Filename" value={download.filename ?? download.name} />
      <DlRow label="Size" value={formatBytes(download.size)} />
      <DlRow label="Received" value={`${formatBytes(download.downloaded)}${download.progress === null ? "" : ` (${Math.round(download.progress * 100)}%)`}`} />
      <DlRow label="Resume support" value="Unknown" />
      <DlRow label="Expected checksum" value={download.checksum_expected ?? "Not set"} />
      <DlRow label="Actual checksum" value={download.checksum_actual ?? "Unavailable"} />
      <DlRow label="Configured connections" value={orDash(download.connections)} />
      <DlRow label="Speed limit" value={download.speed_limit_bps == null ? "—" : download.speed_limit_bps > 0 ? formatSpeed(download.speed_limit_bps) : "None"} />
      <DlRow label="Added" value={dateTime(download.created_at)} />
      <DlRow label="Last updated" value={dateTime(download.updated_at)} />
      {download.etag ? <DlRow label="ETag" value={download.etag} /> : null}
      {download.last_modified ? <DlRow label="Last modified" value={download.last_modified} /> : null}
    </dl>
  );
}

function ConnectionsTab({
  download,
  segments,
  laneSpeeds,
  splitLog,
}: {
  download: ViewDownload;
  segments: SegmentRow[];
  laneSpeeds: Map<number, number>;
  splitLog: SplitEntry[];
}) {
  const laneState = (lane: SegmentRow): string => {
    const len = Math.max(1, lane.end - lane.start);
    if (lane.downloaded >= len) return "Done";
    return "Unknown";
  };
  const sorted = [...segments].sort((a, b) => a.start - b.start);
  return (
    <div>
      <SegmentLanes segments={segments} totalSize={download.size} large />
      <h3 className="detail-h">Segment observations</h3>
      {splitLog.length === 0 ? (
        <p className="muted-note">No new segment lanes observed yet.</p>
      ) : (
        <div className="split-log" aria-label="Segment observations">
          {splitLog.map((e, i) => (
            <span key={`${e.t}-${i}`}>{clockTime(e.t)} · {e.text}</span>
          ))}
        </div>
      )}
      <h3 className="detail-h">Segment lanes</h3>
      {sorted.length === 0 ? (
        <p className="muted-note">No segment data for this download yet.</p>
      ) : (
        <table className="detail-table">
          <thead>
            <tr>
              <th scope="col">Lane</th>
              <th scope="col">State</th>
              <th scope="col">Range</th>
              <th scope="col">Speed</th>
              <th scope="col">Received</th>
              <th scope="col">Retries</th>
            </tr>
          </thead>
          <tbody>
            {sorted.map((lane) => (
              <tr key={lane.idx}>
                <td className="num">{lane.idx}</td>
                <td>{laneState(lane)}</td>
                <td className="num">{formatBytes(lane.start)} to {formatBytes(lane.end)}</td>
                <td className="num">{formatSpeed(laneSpeeds.get(lane.idx))}</td>
                <td className="num">{formatBytes(lane.downloaded)}</td>
                <td className="num">n/a</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </div>
  );
}

function SpeedTab({ history }: { history: number[] }) {
  const stats = useMemo(() => {
    if (history.length === 0) return null;
    const avg = history.reduce((a, b) => a + b, 0) / history.length;
    return { avg, peak: Math.max(...history) };
  }, [history]);
  return (
    <div>
      <SpeedGraph data={history} label="Download speed samples" />
      {stats ? (
        <dl className="dl" style={{ marginTop: 16 }}>
          <DlRow label="Average of samples" value={formatSpeed(stats.avg)} />
          <DlRow label="Peak of samples" value={formatSpeed(stats.peak)} />
        </dl>
      ) : (
        <p className="muted-note">No speed samples yet.</p>
      )}
    </div>
  );
}

function HeadersTab({ download }: { download: ViewDownload }) {
  const requestHeaders = useMemo(() => headerNames(download.headers_json), [download.headers_json]);
  return (
    <div>
      <h3 className="detail-h" style={{ marginTop: 0 }}>Request headers</h3>
      {requestHeaders.unreadable ? (
        <p className="muted-note">Stored headers could not be read.</p>
      ) : requestHeaders.names.length > 0 ? (
        <table className="detail-table">
          <tbody>
            {requestHeaders.names.map((name) => (
              <tr key={name}>
                <td>{name}</td>
                <td>Hidden</td>
              </tr>
            ))}
          </tbody>
        </table>
      ) : (
        <p className="muted-note">No custom request headers.</p>
      )}
      <h3 className="detail-h">Response</h3>
      <dl className="dl">
        <DlRow label="Final URL" value={privateUrlSummary(download.final_url ?? download.url)} />
        <DlRow label="Cookies" value={download.cookies_ref === undefined ? "—" : download.cookies_ref ? "Present (values hidden)" : "None"} />
        <DlRow label="Response headers" value="Not stored for this download" />
      </dl>
    </div>
  );
}

function LogTab({ logs }: { logs: { t: number; text: string }[] }) {
  const copy = async () => {
    const text = logs.map((l) => `${clockTime(l.t)}  ${l.text}`).join("\n");
    try {
      await navigator.clipboard.writeText(text);
      toast.success("Log copied");
    } catch (e) {
      toast.error(errText(e));
    }
  };
  return (
    <div>
      <div className="detail-actions" style={{ marginBottom: 12 }}>
        <Button size="sm" onClick={() => void copy()} disabled={logs.length === 0}>Copy log</Button>
      </div>
      {logs.length === 0 ? (
        <p className="muted-note">No events yet.</p>
      ) : (
        <div className="split-log" aria-label="Download log">
          {logs.map((l, i) => (
            <span key={i}>{clockTime(l.t)} · {l.text}</span>
          ))}
        </div>
      )}
    </div>
  );
}

function MediaTab() {
  const setView = useStore((s) => s.setView);
  return (
    <div>
      <p className="muted-note">Media jobs cannot currently be linked reliably to this download. Matching a URL or filename alone can identify the wrong job.</p>
      <Button onClick={() => setView("media")}>View media jobs</Button>
    </div>
  );
}

function RulesTab({
  download,
  queues,
  categories,
  rules,
}: {
  download: ViewDownload;
  queues: { id: string; name: string }[];
  categories: { id: string; name: string; save_path: string | null }[];
  rules: import("../lib/types").RuleRow[];
}) {
  const matched = rules.filter(
    (r) => r.enabled && ruleMatches(r, download.final_url ?? download.url),
  );
  const queue = queues.find((q) => q.id === download.queue_id);
  const category = download.category_id
    ? categories.find((c) => c.id === download.category_id)
    : undefined;
  return (
    <dl className="dl">
      <DlRow label="Queue" value={queue ? queue.name : orDash(download.queue_id)} />
      <DlRow label="Category" value={category ? category.name : download.category_id === null ? "None" : "—"} />
      {category?.save_path ? <DlRow label="Category save path" value={category.save_path} /> : null}
      <DlRow label="Connections" value={orDash(download.connections)} />
      <DlRow
        label="Speed limit"
        value={download.speed_limit_bps == null ? "—" : download.speed_limit_bps > 0 ? formatSpeed(download.speed_limit_bps) : "None"}
      />
      <h3 className="detail-h">Matched rules</h3>
      {matched.length === 0 ? (
        <p className="muted-note">No rules matched this download.</p>
      ) : (
        <table className="detail-table">
          <tbody>
            {matched.map((r) => (
              <tr key={r.id}>
                <td>{r.name}</td>
                <td className="num">{r.pattern}</td>
                <td>
                  {[
                    r.category_id ? "sets category" : null,
                    r.queue_id ? "sets queue" : null,
                    r.connections ? `${r.connections} connections` : null,
                    r.speed_limit_bps ? `${formatSpeed(r.speed_limit_bps)} limit` : null,
                  ]
                    .filter(Boolean)
                    .join(", ") || "n/a"}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </dl>
  );
}
