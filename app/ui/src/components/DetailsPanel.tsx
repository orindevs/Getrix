import * as Tabs from "@radix-ui/react-tabs";
import { useEffect, useMemo, useRef, useState, type KeyboardEvent, type PointerEvent, type ReactNode } from "react";
import { toast } from "sonner";
import { clockTime, dateTime, formatBytes, formatEta, formatSpeed, hostOf, orDash } from "../lib/format";
import { useStore } from "../lib/store";
import { headerNames } from "../lib/headerPrivacy";
import { privateUrlSummary } from "../lib/urlPrivacy";
import { plainError } from "../lib/plainError";
import { errText, getTransport, isDeveloperDetail } from "../lib/transport";
import type { RuleRow, ViewDownload } from "../lib/types";
import { Button, IconButton } from "./Button";
import { ChevronDownIcon, CopyIcon, FolderIcon, OpenIcon, PauseIcon, PlayIcon, RetryIcon, XIcon } from "./icons";
import { stateLabel } from "./RowMenu";
import { SegmentLanes } from "./SegmentLanes";
import { SpeedGraph } from "./SpeedGraph";

export function ruleMatches(rule: RuleRow, url: string): boolean {
  const host = hostOf(url);
  const path = (() => { try { return new URL(url).pathname.toLowerCase(); } catch { return ""; } })();
  const p = rule.pattern.toLowerCase();
  switch (rule.pattern_type) {
    case "host_suffix": return host === p || host.endsWith(`.${p}`);
    case "host_contains": return host.includes(p);
    case "url_contains": return url.toLowerCase().includes(p);
    case "extension": return path.endsWith(`.${p}`);
  }
}

export function DlRow({ label, value, plain, error }: { label: string; value: string; plain?: boolean; error?: boolean }) {
  return (
    <div className="dl-row">
      <dt>{label}</dt>
      <dd className={`${plain ? "is-plain" : ""} ${error ? "is-error" : ""}`}>{value}</dd>
    </div>
  );
}


// P3: persisted panel width + collapsed sections. Width drives the
// shell grid via the existing --details-w token (App untouched); the
// shell--nodetails 0px column and the <=900px bottom sheet still win.
const WIDTH_KEY = "getrix.detailsWidth";
const COLLAPSED_KEY = "getrix.detailsCollapsed";
const WIDTH_MIN = 280;
const WIDTH_MAX = 560;
const WIDTH_DEFAULT = 330;

function clampWidth(w: number): number {
  return Math.min(WIDTH_MAX, Math.max(WIDTH_MIN, Math.round(w)));
}
function loadWidth(): number {
  try {
    const raw = Number(localStorage.getItem(WIDTH_KEY));
    return Number.isFinite(raw) && raw > 0 ? clampWidth(raw) : WIDTH_DEFAULT;
  } catch { return WIDTH_DEFAULT; }
}
function loadCollapsed(): Record<string, boolean> {
  try {
    const parsed: unknown = JSON.parse(localStorage.getItem(COLLAPSED_KEY) ?? "{}");
    return parsed && typeof parsed === "object" ? (parsed as Record<string, boolean>) : {};
  } catch { return {}; }
}

/** Collapsible overview section: hairline header button, chevron turns,
 *  body unmounts when closed. State persists across downloads/sessions. */
function DetailSection({ id, title, open, onToggle, children }: {
  id: string; title: string; open: boolean; onToggle: (id: string) => void; children: ReactNode;
}) {
  return (
    <section className="details-section" aria-label={title}>
      <button type="button" className="details-section-head" aria-expanded={open}
        aria-controls={`details-section-${id}`} onClick={() => onToggle(id)}>
        <span>{title}</span>
        <ChevronDownIcon width={14} height={14} className={open ? "details-chevron is-open" : "details-chevron"} />
      </button>
      {open ? <div id={`details-section-${id}`}>{children}</div> : null}
    </section>
  );
}

export function DetailsPanel({ download, onClose }: { download: ViewDownload; onClose: () => void }) {
  const allSegments = useStore((s) => s.segments);
  const segments = useMemo(() => allSegments.filter((segment) => segment.download_id === download.id), [allSegments, download.id]);
  const logs = useStore((s) => s.logs[download.id] ?? []);
  const history = useStore((s) => s.selectedSpeedHistory);
  const rules = useStore((s) => s.rules);
  const queues = useStore((s) => s.queues);
  const categories = useStore((s) => s.categories);
  const mode = useStore((s) => s.mode);
  const pause = useStore((s) => s.pause);
  const resume = useStore((s) => s.resume);
  const [tab, setTab] = useState("overview");
  const [width, setWidth] = useState<number>(loadWidth);
  const [collapsed, setCollapsed] = useState<Record<string, boolean>>(loadCollapsed);
  const dragRef = useRef<{ startX: number; startW: number; lastW: number } | null>(null);
  const t = getTransport();

  useEffect(() => {
    document.documentElement.style.setProperty("--details-w", `${width}px`);
  }, [width]);

  const persistWidth = (w: number) => {
    try { localStorage.setItem(WIDTH_KEY, String(clampWidth(w))); } catch { /* private mode */ }
  };
  const applyWidth = (w: number, persist: boolean) => {
    const next = clampWidth(w);
    setWidth(next);
    if (persist) persistWidth(next);
  };
  const onHandlePointerDown = (e: PointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    dragRef.current = { startX: e.clientX, startW: width, lastW: width };
    e.currentTarget.setPointerCapture(e.pointerId);
    e.preventDefault();
  };
  const onHandlePointerMove = (e: PointerEvent<HTMLDivElement>) => {
    const drag = dragRef.current;
    if (!drag) return;
    // Panel sits on the right: dragging its left edge left widens it.
    drag.lastW = clampWidth(drag.startW - (e.clientX - drag.startX));
    applyWidth(drag.lastW, false);
  };
  const endDrag = () => {
    if (!dragRef.current) return;
    persistWidth(dragRef.current.lastW);
    dragRef.current = null;
  };
  const onHandleKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    const step = e.shiftKey ? 48 : 16;
    switch (e.key) {
      case "ArrowLeft": e.preventDefault(); applyWidth(width + step, true); break;
      case "ArrowRight": e.preventDefault(); applyWidth(width - step, true); break;
      case "Home": e.preventDefault(); applyWidth(WIDTH_MIN, true); break;
      case "End": e.preventDefault(); applyWidth(WIDTH_MAX, true); break;
    }
  };
  const toggleSection = (id: string) => {
    setCollapsed((prev) => {
      const next = { ...prev, [id]: !prev[id] };
      try { localStorage.setItem(COLLAPSED_KEY, JSON.stringify(next)); } catch { /* private mode */ }
      return next;
    });
  };
  const section = (id: string, title: string, children: ReactNode) => (
    <DetailSection id={id} title={title} open={!collapsed[id]} onToggle={toggleSection}>{children}</DetailSection>
  );

  const run = (fn: () => Promise<unknown>) => () => fn().catch((e) => { const p = plainError(e); toast.error(p.title, { description: p.detail }); });

  const matchedRules = useMemo(
    () => rules.filter((r) => r.enabled && ruleMatches(r, download.final_url ?? download.url)),
    [rules, download.final_url, download.url],
  );

  const queueName = queues.find((q) => q.id === download.queue_id)?.name ?? orDash(download.queue_id);
  const categoryName = download.category_id ? (categories.find((c) => c.id === download.category_id)?.name ?? "—") : download.category_id === null ? "None" : "—";
  const isActive = download.state === "downloading" || download.state === "probing";

  const speedStats = useMemo(() => {
    if (history.length === 0) return null;
    const avg = history.reduce((a, b) => a + b, 0) / history.length;
    const peak = Math.max(...history);
    return { avg, peak };
  }, [history]);

  const customHeaders = useMemo(() => headerNames(download.headers_json), [download.headers_json]);

  const copyLog = async () => {
    const text = logs.map((l) => `${clockTime(l.t)}  ${l.text}`).join("\n");
    try {
      await navigator.clipboard.writeText(text);
      toast.success("Log copied");
    } catch (e) {
      toast.error(errText(e));
    }
  };

  return (
    <aside className="details" aria-label="Download details">
      <div
        className="details-resize"
        role="separator"
        aria-orientation="vertical"
        aria-label="Resize details panel"
        aria-valuemin={WIDTH_MIN}
        aria-valuemax={WIDTH_MAX}
        aria-valuenow={width}
        aria-valuetext={`${width} pixels wide`}
        tabIndex={0}
        title="Drag to resize · double-click to reset"
        onPointerDown={onHandlePointerDown}
        onPointerMove={onHandlePointerMove}
        onPointerUp={endDrag}
        onPointerCancel={endDrag}
        onKeyDown={onHandleKeyDown}
        onDoubleClick={() => applyWidth(WIDTH_DEFAULT, true)}
      />
      <div className="details-head">
        <div style={{ display: "flex", gap: 8, alignItems: "flex-start" }}>
          <div style={{ flex: 1, minWidth: 0 }}>
            <div className="details-name">{download.name}</div>
            <div className="details-sub">{hostOf(download.final_url ?? download.url)}</div>
          </div>
          <IconButton label="Close details" variant="ghost" onClick={onClose}><XIcon /></IconButton>
        </div>
      </div>

      <Tabs.Root value={tab} onValueChange={setTab} style={{ display: "flex", flexDirection: "column", flex: 1, minHeight: 0 }}>
        <Tabs.List className="tabs-list" aria-label="Details sections">
          <Tabs.Trigger className="tabs-trigger" value="overview">Overview</Tabs.Trigger>
          <Tabs.Trigger className="tabs-trigger" value="segments">Segments</Tabs.Trigger>
          <Tabs.Trigger className="tabs-trigger" value="speed">Speed</Tabs.Trigger>
          <Tabs.Trigger className="tabs-trigger" value="headers">Headers</Tabs.Trigger>
          <Tabs.Trigger className="tabs-trigger" value="log">Log</Tabs.Trigger>
          {mode === "advanced" ? <Tabs.Trigger className="tabs-trigger" value="media">Media</Tabs.Trigger> : null}
          {mode === "advanced" ? <Tabs.Trigger className="tabs-trigger" value="rules">Rules matched</Tabs.Trigger> : null}
        </Tabs.List>

        <Tabs.Content value="overview" className="tabs-content">
          {section("transfer", "Transfer", (
            <dl className="dl">
              <div className="dl-row">
                <dt>Status</dt>
                <dd className="is-plain"><span className={`state-text ${download.state === "failed" ? "is-failed" : download.state === "completed" ? "is-completed" : ""}`}>{stateLabel(download)}</span></dd>
              </div>
              <DlRow label="Size" value={formatBytes(download.size)} />
              <DlRow label="Received" value={`${formatBytes(download.downloaded)}${download.progress === null ? "" : ` (${Math.round(download.progress * 100)}%)`}`} />
              {isActive ? <DlRow label="Speed" value={formatSpeed(download.speedBps)} /> : null}
              {isActive ? <DlRow label="Time left" value={formatEta(download.etaSeconds)} /> : null}
              <DlRow label="Configured connections" value={orDash(download.connections)} />
              <DlRow label="Speed limit" value={download.speed_limit_bps == null ? "—" : download.speed_limit_bps > 0 ? formatSpeed(download.speed_limit_bps) : "None"} />
            </dl>
          ))}
          {section("location", "Location & source", (
            <dl className="dl">
              <DlRow label="Save path" value={orDash(download.save_path)} />
              <DlRow label="URL" value={privateUrlSummary(download.url)} />
              {download.final_url && download.final_url !== download.url ? <DlRow label="Final URL" value={privateUrlSummary(download.final_url)} /> : null}
              <DlRow label="Queue" value={queueName} />
              <DlRow label="Category" value={categoryName} />
              <DlRow label="Priority" value={orDash(download.priority)} />
              <DlRow label="Source" value={orDash(download.source)} />
              <DlRow label="Added" value={dateTime(download.created_at)} />
            </dl>
          ))}
          {download.etag || download.checksum_expected || download.checksum_actual || (download.state === "failed" && download.error)
            ? section("integrity", "Integrity", (
              <dl className="dl">
                {download.etag ? <DlRow label="ETag" value={download.etag} /> : null}
                {download.checksum_expected ? <DlRow label="Expected checksum" value={download.checksum_expected} /> : null}
                {download.checksum_actual ? <DlRow label="Actual checksum" value={download.checksum_actual} /> : null}
                {download.state === "failed" && download.error ? (
                  <>
                    <DlRow label="Error" value={`${plainError(download.error).title} — ${plainError(download.error).detail}`} error />
                    {isDeveloperDetail() && plainError(download.error).technical ? (
                      <DlRow label="Technical detail" value={plainError(download.error).technical} />
                    ) : null}
                  </>
                ) : null}
              </dl>
            ))
            : null}
        </Tabs.Content>

        <Tabs.Content value="segments" className="tabs-content">
          {segments.length > 0 ? (
            <SegmentLanes segments={segments} totalSize={download.size} />
          ) : (
            <div className="panel-empty">
              <span>Segment lanes appear once the download starts transferring.</span>
            </div>
          )}
        </Tabs.Content>

        <Tabs.Content value="speed" className="tabs-content">
          <SpeedGraph data={history} label={`Speed history for ${download.name}`} />
          {speedStats ? (
            <dl className="dl" style={{ marginTop: 12 }}>
              <DlRow label="Current" value={formatSpeed(download.speedBps)} />
              <DlRow label="Average of samples" value={formatSpeed(speedStats.avg)} />
              <DlRow label="Peak of samples" value={formatSpeed(speedStats.peak)} />
              <DlRow label="Samples" value={String(history.length)} />
            </dl>
          ) : (
            <p className="muted-note" style={{ marginTop: 12 }}>Collecting speed samples…</p>
          )}
        </Tabs.Content>

        <Tabs.Content value="headers" className="tabs-content">
          <dl className="dl">
            {download.final_url ? <DlRow label="Final URL" value={privateUrlSummary(download.final_url)} /> : null}
            {download.etag ? <DlRow label="ETag" value={download.etag} /> : null}
            {download.last_modified ? <DlRow label="Last-Modified" value={download.last_modified} /> : null}
            {download.referer ? <DlRow label="Referer" value="Configured (value hidden)" /> : null}
            <DlRow label="Cookies" value={download.cookies_ref === undefined ? "—" : download.cookies_ref ? "Present (value hidden)" : "None"} />
          </dl>
          {customHeaders.unreadable ? (
            <p className="muted-note" style={{ marginTop: 12 }}>Stored headers could not be read.</p>
          ) : customHeaders.names.length > 0 ? (
            <dl className="dl" style={{ marginTop: 12 }}>
              {customHeaders.names.map((name) => <DlRow key={name} label={name} value="Hidden" />)}
            </dl>
          ) : (
            <p className="muted-note" style={{ marginTop: 12 }}>No custom headers.</p>
          )}
        </Tabs.Content>

        <Tabs.Content value="log" className="tabs-content">
          <div style={{ display: "flex", justifyContent: "flex-end", marginBottom: 8 }}>
            <Button size="sm" variant="ghost" onClick={() => void copyLog()}><CopyIcon width={16} height={16} /> Copy log</Button>
          </div>
          {logs.length > 0 ? (
            <div className="log-list">
              {logs.map((l, i) => (
                <div className="log-row" key={i}>
                  <span className="log-t">{clockTime(l.t)}</span>
                  <span>{l.text}</span>
                </div>
              ))}
            </div>
          ) : (
            <p className="muted-note">No events recorded this session.</p>
          )}
        </Tabs.Content>

        {mode === "advanced" ? (
          <Tabs.Content value="media" className="tabs-content">
            <div className="panel-empty" style={{ display: "flex", flexDirection: "column", gap: 10, alignItems: "flex-start" }}>
              <span>
                {download.source === "ytdlp"
                  ? "Media download: job and format details live in the Media view."
                  : "This is a direct download. Media jobs for video and audio pages live in the Media view."}
              </span>
              <Button size="sm" onClick={() => useStore.getState().setView("media")}>Open Media view</Button>
            </div>
          </Tabs.Content>
        ) : null}

        {mode === "advanced" ? (
          <Tabs.Content value="rules" className="tabs-content">
            {matchedRules.length > 0 ? (
              <div className="log-list">
                {matchedRules.map((r) => (
                  <div className="log-row" key={r.id} style={{ gridTemplateColumns: "minmax(0,1fr) auto" }}>
                    <span>{r.name}</span>
                    <span className="log-t">{r.pattern_type}</span>
                  </div>
                ))}
              </div>
            ) : (
              <p className="muted-note">No active rules match this download.</p>
            )}
            <p className="muted-note" style={{ marginTop: 12 }}>Evaluated locally against the active rule list.</p>
          </Tabs.Content>
        ) : null}
      </Tabs.Root>

      <div className="details-actions">
        {download.state === "completed" ? (
          <>
            <Button variant="primary" size="sm" onClick={run(() => t.openFile(download.id))}><OpenIcon width={16} height={16} /> Open file</Button>
            <Button size="sm" onClick={run(() => t.revealInFolder(download.id))}><FolderIcon width={16} height={16} /> Reveal</Button>
          </>
        ) : download.state === "failed" ? (
          <>
            <Button variant="primary" size="sm" onClick={run(() => resume(download.id))}><RetryIcon width={16} height={16} /> Retry</Button>
            <Button size="sm" onClick={run(() => t.revealInFolder(download.id))}><FolderIcon width={16} height={16} /> Reveal</Button>
          </>
        ) : isActive ? (
          <>
            <Button size="sm" onClick={run(() => pause(download.id))}><PauseIcon width={16} height={16} /> Pause</Button>
            <Button size="sm" onClick={run(() => t.revealInFolder(download.id))}><FolderIcon width={16} height={16} /> Reveal</Button>
          </>
        ) : download.state === "paused" || download.state === "cancelled" ? (
          <>
            <Button variant="primary" size="sm" onClick={run(() => resume(download.id))}><PlayIcon width={16} height={16} /> Resume</Button>
            <Button size="sm" onClick={run(() => t.revealInFolder(download.id))}><FolderIcon width={16} height={16} /> Reveal</Button>
          </>
        ) : (
          <>
            <Button size="sm" disabled>Waiting for a slot</Button>
            <Button size="sm" onClick={run(() => t.revealInFolder(download.id))}><FolderIcon width={16} height={16} /> Reveal</Button>
          </>
        )}
        <span style={{ flex: 1 }} />
        <IconButton label="Copy full URL (may contain secrets)" variant="ghost" onClick={() => void navigator.clipboard.writeText(download.url).then(() => toast.success("Full URL copied", { description: "It may contain private information." })).catch((e) => toast.error(errText(e)))}><CopyIcon /></IconButton>
      </div>
    </aside>
  );
}
