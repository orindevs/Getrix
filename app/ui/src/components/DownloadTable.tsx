import * as ContextMenu from "@radix-ui/react-context-menu";
import * as DropdownMenu from "@radix-ui/react-dropdown-menu";
import { useVirtualizer } from "@tanstack/react-virtual";
import { memo, useEffect, useMemo, useRef, type KeyboardEvent, type MouseEvent } from "react";
import { toast } from "sonner";
import { formatBytes, formatEta, formatSpeed, hostOf } from "../lib/format";
import { useStore } from "../lib/store";
import { plainError } from "../lib/plainError";
import { getTransport } from "../lib/transport";
import { useEasedNumber } from "../lib/useEasedNumber";
import type { ViewDownload } from "../lib/types";
import { IconButton } from "./Button";
import { RowThumb } from "./FileTypeIcon";
import { DotsIcon, OpenIcon, PauseIcon, PlayIcon, RetryIcon } from "./icons";
import { ProgressRing } from "./ConceptHome";
import { DownloadMenuItems, stateLabel } from "./RowMenu";
import { useTranslation } from "react-i18next";

function Highlighted({ text, terms }: { text: string; terms: string[] }) {
  if (terms.length === 0) return <>{text}</>;
  const lower = text.toLowerCase();
  const parts: { s: string; hit: boolean }[] = [];
  let i = 0;
  while (i < text.length) {
    let hitAt = -1;
    let hitLen = 0;
    for (const term of terms) {
      const at = lower.indexOf(term, i);
      if (at >= 0 && (hitAt < 0 || at < hitAt)) { hitAt = at; hitLen = term.length; }
    }
    if (hitAt < 0) { parts.push({ s: text.slice(i), hit: false }); break; }
    if (hitAt > i) parts.push({ s: text.slice(i, hitAt), hit: false });
    parts.push({ s: text.slice(hitAt, hitAt + hitLen), hit: true });
    i = hitAt + hitLen;
  }
  return (
    <>
      {parts.map((p, idx) => (p.hit ? <mark key={idx} className="hl">{p.s}</mark> : <span key={idx}>{p.s}</span>))}
    </>
  );
}

interface RowProps {
  d: ViewDownload;
  selected: boolean;
  checked: boolean;
  advanced: boolean;
  queueName: string | null;
  categoryName: string | null;
  terms: string[];
  enterDelay: number | null;
  onClick: (e: MouseEvent, d: ViewDownload) => void;
  onDoubleClick: (d: ViewDownload) => void;
}

const RowView = memo(function RowView({ d, selected, checked, advanced, queueName, categoryName, terms, enterDelay, onClick, onDoubleClick }: RowProps) {
  const { t } = useTranslation();
  const pause = useStore((s) => s.pause);
  const resume = useStore((s) => s.resume);
  const tp = getTransport();
  const act = (fn: () => Promise<unknown>) => (e: MouseEvent) => {
    e.stopPropagation();
    fn().catch((err) => {
      const p = plainError(err);
      toast.error(p.title, { description: p.detail });
    });
  };
  const easedSpeed = useEasedNumber(d.speedBps);

  const isActive = d.state === "downloading" || d.state === "probing";
  const fillCls = [
    "progress-fill",
    d.state === "paused" || d.state === "cancelled" || d.state === "queued" ? "is-paused" : "",
    d.state === "completed" ? "is-completed" : "",
    d.state === "failed" ? "is-failed" : "",
  ].filter(Boolean).join(" ");
  // Heuristic resume trust (U2): interrupted transfers with validators or partial bytes.
  const resumable =
    (d.state === "paused" || d.state === "cancelled" || d.state === "failed") &&
    (Boolean(d.etag) || Boolean(d.last_modified) || (d.downloaded > 0 && d.size !== null));
  const failTitle =
    d.state === "failed" && d.error
      ? `${plainError(d.error).title} — ${plainError(d.error).detail}`
      : undefined;
  // P2 second metadata line: state · received/size · percent · host,
  // so a row answers "what, how far, from where" without opening details.
  // The numeric columns on the right keep size/speed/ETA; this line is
  // progress + provenance, truncated as one unit.
  const host = hostOf(d.final_url ?? d.url);
  const metaParts = [
    stateLabel(d),
    d.size !== null && d.state !== "completed"
      ? `${formatBytes(d.downloaded)} of ${formatBytes(d.size)}`
      : d.downloaded > 0 && d.state !== "completed"
        ? `${formatBytes(d.downloaded)} received`
        : null,
    d.progress !== null && d.state !== "completed" ? `${Math.round(d.progress * 100)}%` : null,
    host || null,
    !advanced && categoryName ? categoryName : null,
  ].filter(Boolean) as string[];

  return (
    <ContextMenu.Root>
      <ContextMenu.Trigger asChild>
        <div
          className={`drow ${selected ? "is-selected" : ""} ${checked ? "is-checked" : ""} ${enterDelay !== null ? "row-enter" : ""}`}
          role="row"
          aria-selected={selected}
          aria-label={d.name}
          style={enterDelay !== null ? { animationDelay: `${enterDelay}ms` } : undefined}
          draggable
          onDragStart={(e) => {
            // Internal ids only: dragging a row out must not export
            // the full (possibly signed) URL to other apps.
            e.dataTransfer.setData("application/x-getrix-ids", checked ? useStore.getState().checkedIds.join(",") : d.id);
            e.dataTransfer.effectAllowed = "move";
          }}
          onClick={(e) => onClick(e, d)}
          onDoubleClick={() => onDoubleClick(d)}
        >
          <div className="name-cell" role="gridcell">
            <RowThumb name={d.filename ?? d.name} source={d.source} url={d.url} />
            <div className="name-stack">
            <div className="name-line">
              <span className="name"><Highlighted text={d.name} terms={terms} /></span>
              {advanced && d.connections > 1 ? <span className="badge">×{d.connections}</span> : null}
              {advanced && queueName ? <span className="badge">{queueName}</span> : null}
              {advanced && categoryName ? <span className="badge">{categoryName}</span> : null}
              {advanced && d.speed_limit_bps > 0 ? <span className="badge">{formatSpeed(d.speed_limit_bps)}</span> : null}
              {resumable ? <span className="badge" title="Can resume from existing bytes">{t("table.resumable")}</span> : null}
            </div>
            <div className="sub-line">
              <span className={`sub-text ${d.state === "failed" ? "is-error" : ""}`} title={failTitle ?? metaParts.join(" · ")}>{metaParts.join(" · ")}</span>
            </div>
            <div className="progress row-progress" role="progressbar" aria-valuenow={d.progress === null ? undefined : Math.round(d.progress * 100)} aria-valuemin={0} aria-valuemax={100} aria-label={t("table.progress", { name: d.name })}>
              {d.progress !== null ? <div className={fillCls} style={{ transform: `scaleX(${d.progress})` }} /> : null}
            </div>
            </div>
          </div>
          <div className="cell-num r" role="gridcell">{formatBytes(d.size)}</div>
          <div className="cell-num r" role="gridcell">{isActive ? formatSpeed(easedSpeed) : "—"}</div>
          <div className="cell-num r" role="gridcell">{d.state === "completed" ? "—" : formatEta(d.etaSeconds)}</div>
          <div className="cell-ring" role="gridcell">
            <ProgressRing pct={d.progress} size={48} label={t("table.progress", { name: d.name })} />
          </div>
          <div className="row-actions" role="gridcell" onClick={(e) => e.stopPropagation()}>
            {isActive ? (
              <IconButton row label={t("common.pause")} onClick={act(() => pause(d.id))}><PauseIcon /></IconButton>
            ) : d.state === "paused" || d.state === "cancelled" ? (
              <IconButton row label={t("common.resume")} onClick={act(() => resume(d.id))}><PlayIcon /></IconButton>
            ) : d.state === "failed" ? (
              <IconButton row label={t("common.retry")} variant="primary" onClick={act(() => resume(d.id))}><RetryIcon /></IconButton>
            ) : d.state === "completed" ? (
              <IconButton row label={t("table.open_file")} onClick={act(() => tp.openFile(d.id))}><OpenIcon /></IconButton>
            ) : null}
            <DropdownMenu.Root>
              <DropdownMenu.Trigger asChild>
                <IconButton row label={t("table.more_actions")}><DotsIcon /></IconButton>
              </DropdownMenu.Trigger>
              <DropdownMenu.Portal>
                <DropdownMenu.Content className="menu-content" align="end" sideOffset={4}>
                  <DownloadMenuItems download={d} kind="dropdown" />
                </DropdownMenu.Content>
              </DropdownMenu.Portal>
            </DropdownMenu.Root>
          </div>
        </div>
      </ContextMenu.Trigger>
      <ContextMenu.Portal>
        <ContextMenu.Content className="menu-content">
          <DownloadMenuItems download={d} kind="context" />
        </ContextMenu.Content>
      </ContextMenu.Portal>
    </ContextMenu.Root>
  );
});

interface TableProps {
  items: ViewDownload[];
  terms: string[];
  onPlainSelect: () => void;
  onToggleDetails: () => void;
  sortKey?: string;
  sortDir?: 1 | -1;
}

export function DownloadTable({ items, terms, onPlainSelect, onToggleDetails, sortKey, sortDir }: TableProps) {
  const { t } = useTranslation();
  const ariaSort = (key: string): "ascending" | "descending" | "none" =>
    sortKey === key ? (sortDir === 1 ? "ascending" : "descending") : "none";
  const selectedId = useStore((s) => s.selectedId);
  const checkedIds = useStore((s) => s.checkedIds);
  const density = useStore((s) => s.density);
  const mode = useStore((s) => s.mode);
  const queues = useStore((s) => s.queues);
  const categories = useStore((s) => s.categories);
  const setSelected = useStore((s) => s.setSelected);
  const toggleChecked = useStore((s) => s.toggleChecked);
  const rangeSelect = useStore((s) => s.rangeSelect);
  const clearChecked = useStore((s) => s.clearChecked);
  const pause = useStore((s) => s.pause);
  const resume = useStore((s) => s.resume);

  const scrollRef = useRef<HTMLDivElement>(null);
  const seenRef = useRef<Set<string>>(new Set());
  const rowH = density === "compact" ? 74 : 88; // concept card + 10px gap

  const virt = useVirtualizer({
    count: items.length,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => rowH,
    overscan: 8,
  });

  useEffect(() => { virt.measure(); }, [rowH, virt]);

  // Row-enter animation: new rows fade/rise 200ms; stagger only on first
  // paint (max 6 rows), per docs/04 §6.
  const enterDelays = useMemo(() => {
    const delays = new Map<string, number>();
    const seen = seenRef.current;
    const firstPaint = seen.size === 0;
    let batch = 0;
    for (const it of items) {
      if (!seen.has(it.id)) {
        seen.add(it.id);
        if (batch < 6) delays.set(it.id, firstPaint ? batch * 40 : 0);
        batch += 1;
      }
    }
    return delays;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [items]);

  const orderedIds = useMemo(() => items.map((i) => i.id), [items]);
  const queueNameById = useMemo(() => new Map(queues.map((q) => [q.id, q.name])), [queues]);
  const categoryNameById = useMemo(() => new Map(categories.map((c) => [c.id, c.name])), [categories]);

  const handleClick = (e: MouseEvent, d: ViewDownload) => {
    if (e.metaKey || e.ctrlKey) {
      toggleChecked(d.id);
      setSelected(d.id);
    } else if (e.shiftKey) {
      rangeSelect(d.id, orderedIds);
      setSelected(d.id);
    } else {
      clearChecked();
      toggleChecked(d.id);
      setSelected(d.id);
      onPlainSelect();
    }
  };

  const handleDoubleClick = (d: ViewDownload) => {
    // Double-click opens the file (completed, or a partial file already
    // on disk); with nothing on disk yet it opens details instead.
    if (d.state === "completed" || (d.filename && d.downloaded > 0)) {
      getTransport().openFile(d.id).catch((err) => {
        const p = plainError(err, "Couldn't open that file");
        toast.error(p.title, {
          description: p.detail,
          action: { label: "Open details", onClick: () => useStore.getState().openDownload(d.id) },
        });
      });
    } else {
      useStore.getState().openDownload(d.id);
    }
  };

  const moveSelection = (delta: number) => {
    if (items.length === 0) return;
    const cur = selectedId ? items.findIndex((i) => i.id === selectedId) : -1;
    const next = Math.min(items.length - 1, Math.max(0, (cur < 0 ? 0 : cur) + delta));
    const target = items[next];
    if (target) {
      setSelected(target.id);
      virt.scrollToIndex(next, { align: "auto" });
    }
  };

  const onKeyDown = (e: KeyboardEvent) => {
    const page = Math.max(1, Math.floor((scrollRef.current?.clientHeight ?? 400) / rowH) - 1);
    switch (e.key) {
      case "ArrowDown": e.preventDefault(); moveSelection(1); break;
      case "ArrowUp": e.preventDefault(); moveSelection(-1); break;
      case "PageDown": e.preventDefault(); moveSelection(page); break;
      case "PageUp": e.preventDefault(); moveSelection(-page); break;
      case "Home": e.preventDefault(); moveSelection(-items.length); break;
      case "End": e.preventDefault(); moveSelection(items.length); break;
      case " ": {
        e.preventDefault();
        e.stopPropagation();
        const d = items.find((i) => i.id === selectedId);
        if (!d) break;
        const fn = d.state === "downloading" || d.state === "probing" ? pause : resume;
        fn(d.id).catch((err) => { const p = plainError(err); toast.error(p.title, { description: p.detail }); });
        break;
      }
    }
  };

  return (
    <div role="grid" aria-rowcount={items.length + 1} aria-label={t("table.downloads")} style={{ display: "flex", flexDirection: "column", flex: 1, minHeight: 0 }}>
      <div className="table-head" role="row">
        <span role="columnheader" aria-sort={ariaSort("name")}>{t("table.name")}</span>
        <span role="columnheader" className="r" aria-sort={ariaSort("size")}>{t("table.size")}</span>
        <span role="columnheader" className="r" aria-sort={ariaSort("speed")}>{t("table.speed")}</span>
        <span role="columnheader" className="r">{t("table.left")}</span>
        <span role="columnheader" aria-label={t("table.progress", { name: "" })} />
        <span role="columnheader" aria-label={t("table.actions")} />
      </div>
      <div
        ref={scrollRef}
        className="table-scroll"
        role="rowgroup"
        tabIndex={0}
        onKeyDown={onKeyDown}
      >
        <div role="presentation" style={{ height: virt.getTotalSize(), position: "relative" }}>
          {virt.getVirtualItems().map((vi) => {
            const d = items[vi.index];
            if (!d) return null;
            return (
              <div
                key={d.id}
                role="presentation"
                style={{
                  position: "absolute",
                  top: 0,
                  left: 0,
                  right: 0,
                  transform: `translateY(${vi.start}px)`,
                }}
              >
                <RowView
                  d={d}
                  selected={d.id === selectedId}
                  checked={checkedIds.includes(d.id)}
                  advanced={mode === "advanced"}
                  queueName={queueNameById.get(d.queue_id) ?? null}
                  categoryName={d.category_id ? (categoryNameById.get(d.category_id) ?? null) : null}
                  terms={terms}
                  enterDelay={enterDelays.get(d.id) ?? null}
                  onClick={handleClick}
                  onDoubleClick={handleDoubleClick}
                />
              </div>
            );
          })}
        </div>
      </div>
    </div>
  );
}
