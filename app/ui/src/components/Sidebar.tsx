import { motion } from "motion/react";
import { useEffect, useState, type DragEvent, type ReactNode } from "react";
import { toast } from "sonner";
import { useStore } from "../lib/store";
import { errText, getTransport } from "../lib/transport";
import type { SidebarFilter } from "../lib/types";
import { useTranslation } from "react-i18next";
import { formatBytes } from "../lib/format";
import { ProgressRing, useConceptStats } from "./ConceptHome";
import {
  CalendarIcon, CheckCircleIcon, ChevronDownIcon, CircleDashedIcon, ClockIcon, DownloadIcon, GaugeIcon, GridIcon, HomeIcon,
  HistoryIcon, LayersIcon, ListIcon, MagnetIcon, RetryIcon, SearchIcon, SlidersIcon,
  TrashIcon, XIcon,
} from "./icons";

function PinIcon({ filled }: { filled?: boolean }) {
  return (
    <svg
      aria-hidden="true"
      width="16"
      height="16"
      viewBox="0 0 24 24"
      fill={filled ? "currentColor" : "none"}
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      <path d="M12 17v5" />
      <path d="M9 10.76V3h6v7.76l2 3.24H7l2-3.24z" />
    </svg>
  );
}

function Square({ motionOn }: { motionOn: boolean }) {
  if (motionOn) {
    return (
      <motion.span
        layoutId="sidebar-square"
        className="side-square"
        transition={{ duration: 0.3, ease: [0.32, 0.72, 0, 1] }}
      />
    );
  }
  return <span className="side-square" aria-hidden="true" />;
}

interface ItemProps {
  icon: ReactNode;
  label: string;
  count?: number;
  selected: boolean;
  motionOn: boolean;
  onClick: () => void;
  onDragOver?: (e: DragEvent) => void;
  onDragLeave?: () => void;
  onDrop?: (e: DragEvent) => void;
  dragOver?: boolean;
}

function SideItem({ icon, label, count, selected, motionOn, onClick, onDragOver, onDragLeave, onDrop, dragOver }: ItemProps) {
  return (
    <button
      type="button"
      className={`side-item press ${selected ? "is-selected" : ""} ${dragOver ? "is-dragover" : ""}`}
      aria-current={selected ? "page" : undefined}
      aria-label={dragOver ? `Drop to move to ${label}` : label}
      title={label}
      onClick={onClick}
      onDragOver={onDragOver}
      onDragLeave={onDragLeave}
      onDrop={onDrop}
    >
      {selected ? <Square motionOn={motionOn} /> : null}
      {icon}
      <span className="side-label">{label}</span>
      {/* key=count remounts the badge so the count-bump animation replays on change */}
      {count !== undefined ? <span className={`side-count ${count === 0 ? "is-zero" : ""}`} key={count}>{count}</span> : null}
    </button>
  );
}

type SectionId = "saved" | "workspace" | "queues" | "categories";
const SECTION_KEY = "getrix.sidebar.sections";
const EMPTY_KEY = "getrix.sidebar.showEmptyCategories";
const RAIL_KEY = "getrix.sidebar.rail";

function loadSections(): Record<SectionId, boolean> {
  const fallback = { saved: true, workspace: true, queues: true, categories: true };
  try { return { ...fallback, ...JSON.parse(localStorage.getItem(SECTION_KEY) ?? "{}") }; }
  catch { return fallback; }
}

function SectionHeader({ label, open, onToggle, children }: {
  label: string; open: boolean; onToggle: () => void; children?: ReactNode;
}) {
  return (
    <div className="side-section">
      <button type="button" className="side-section-toggle" aria-expanded={open} onClick={onToggle}>
        <ChevronDownIcon width={14} height={14} /><span>{label}</span>
      </button>
      <span className="spacer" />
      {children}
    </div>
  );
}

/** Concept sidebar storage card: real downloaded bytes vs known total
 *  size, ringed; Manage opens Settings → Downloads. */
function StorageCard() {
  const stats = useConceptStats();
  const setView = useStore((s) => s.setView);
  return (
    <div className="concept-storage-card" aria-label="Storage used by downloads">
      <ProgressRing pct={stats.storedPct} size={54}
        label={stats.storedPct === null ? "Storage share unknown" : `${Math.round(stats.storedPct * 100)}% of download size on disk`} />
      <span className="concept-storage-label">Storage</span>
      <span className="concept-storage-value">{formatBytes(stats.stored)}</span>
      <span className="concept-storage-sub">
        {stats.storedTotal !== null ? `of ${formatBytes(stats.storedTotal)} download size` : "downloaded so far"}
        {stats.storedPct !== null ? ` · ${Math.round(stats.storedPct * 100)}%` : ""}
        {stats.diskFree !== null ? ` · ${formatBytes(stats.diskFree)} free` : ""}
      </span>
      <button type="button" className="concept-storage-manage" onClick={() => setView("settings", "downloads")}>
        Manage
      </button>
    </div>
  );
}

export function Sidebar() {
  const { t } = useTranslation();
  const downloads = useStore((s) => s.downloads);
  const total = useStore((s) => s.total);
  const view = useStore((s) => s.view);
  const mode = useStore((s) => s.mode);
  const motionPref = useStore((s) => s.motion);
  const sidebarFilter = useStore((s) => s.sidebarFilter);
  const setSidebarFilter = useStore((s) => s.setSidebarFilter);
  const setView = useStore((s) => s.setView);
  const searchQuery = useStore((s) => s.searchQuery);
  const setSearchQuery = useStore((s) => s.setSearchQuery);
  const savedFilters = useStore((s) => s.savedFilters);
  const removeFilter = useStore((s) => s.removeFilter);
  const toggleFilterPin = useStore((s) => s.toggleFilterPin);
  const categories = useStore((s) => s.categories);
  const queues = useStore((s) => s.queues);
  const refreshLists = useStore((s) => s.refreshLists);
  const [dragOverId, setDragOverId] = useState<string | null>(null);
  const [sections, setSections] = useState<Record<SectionId, boolean>>(loadSections);
  const [showEmptyCats, setShowEmptyCats] = useState(() => { try { return localStorage.getItem(EMPTY_KEY) === "1"; } catch { return false; } });
  const [rail, setRail] = useState(() => { try { return localStorage.getItem(RAIL_KEY) === "1"; } catch { return false; } });
  useEffect(() => { document.documentElement.dataset.sidebar = rail ? "rail" : "compact"; }, [rail]);
  const toggleSection = (id: SectionId) => setSections((cur) => {
    const next = { ...cur, [id]: !cur[id] };
    try { localStorage.setItem(SECTION_KEY, JSON.stringify(next)); } catch { /* private mode */ }
    return next;
  });
  const [addingCategory, setAddingCategory] = useState(false);
  const [categoryName, setCategoryName] = useState("");

  const motionOn = motionPref === "full";
  const listComplete = total <= downloads.length;
  const count = (pred: (v: (typeof downloads)[number]) => boolean) => downloads.filter(pred).length;
  const counts = {
    all: total,
    downloading: count((d) => d.state === "downloading" || d.state === "probing"),
    queued: count((d) => d.state === "queued"),
    unfinished: count((d) => d.state !== "completed" && d.state !== "cancelled"),
    completed: count((d) => d.state === "completed"),
    failed: count((d) => d.state === "failed"),
  };

  const isFilter = (f: SidebarFilter) =>
    view === "downloads" && JSON.stringify(sidebarFilter) === JSON.stringify(f);

  const goFilter = (f: SidebarFilter) => {
    setView("downloads");
    setSidebarFilter(f);
  };

  const dropHandlers = (queueId: string, queueName: string) => ({
    onDragOver: (e: DragEvent) => {
      if (!Array.from(e.dataTransfer.types).includes("application/x-getrix-ids")) return;
      e.preventDefault();
      e.dataTransfer.dropEffect = "move";
      setDragOverId(queueId);
    },
    onDragLeave: () => setDragOverId((cur) => (cur === queueId ? null : cur)),
    onDrop: async (e: DragEvent) => {
      const raw = e.dataTransfer.getData("application/x-getrix-ids");
      if (!raw) return;
      e.preventDefault();
      e.stopPropagation();
      setDragOverId(null);
      const ids = [...new Set(raw.split(",").filter(Boolean))];
      const tp = getTransport();
      let moved = 0;
      let failed = 0;
      let firstError = "";
      for (const id of ids) {
        try { await tp.command("move_to_queue", { id, queue_id: queueId }); moved += 1; }
        catch (err) { failed += 1; if (!firstError) firstError = errText(err); }
      }
      if (moved > 0) toast.success(`${t("rowmenu.moved_queue")}: ${queueName}`);
      if (failed > 0) toast.error(firstError);
    },
  });

  // Same drag payload as queues, but assigns a category instead.
  const categoryDropHandlers = (categoryId: string) => ({
    onDragOver: (e: DragEvent) => {
      if (!Array.from(e.dataTransfer.types).includes("application/x-getrix-ids")) return;
      e.preventDefault();
      e.dataTransfer.dropEffect = "move";
      setDragOverId(`cat:${categoryId}`);
    },
    onDragLeave: () => setDragOverId((cur) => (cur === `cat:${categoryId}` ? null : cur)),
    onDrop: async (e: DragEvent) => {
      const raw = e.dataTransfer.getData("application/x-getrix-ids");
      if (!raw) return;
      e.preventDefault();
      e.stopPropagation();
      setDragOverId(null);
      const ids = [...new Set(raw.split(",").filter(Boolean))];
      const t = getTransport();
      let moved = 0;
      let failed = 0;
      let firstError = "";
      for (const id of ids) {
        try {
          await t.command("download_set_category", { id, category_id: categoryId });
          moved += 1;
        } catch (err) {
          failed += 1;
          if (!firstError) firstError = errText(err);
        }
      }
      if (moved > 0) toast.success(`${moved} download${moved === 1 ? "" : "s"} categorized`);
      if (failed > 0) toast.error(`${failed} download${failed === 1 ? "" : "s"} could not be categorized`, { description: firstError });
    },
  });

  const submitCategory = async () => {
    const name = categoryName.trim();
    if (!name) return;
    try {
      await getTransport().command("category_create", { name });
      setCategoryName("");
      setAddingCategory(false);
      await refreshLists();
    } catch (err) {
      toast.error(errText(err));
    }
  };

  const retryAllFailed = async () => {
    const targets = downloads.filter((d) => d.state === "failed");
    if (targets.length === 0) return;
    const t2 = getTransport();
    let ok = 0;
    let firstError = "";
    for (const d of targets) {
      try {
        await t2.command("retry", { id: d.id });
        ok += 1;
      } catch (err) {
        if (!firstError) firstError = errText(err);
      }
    }
    if (ok > 0) toast.success(`Retrying ${ok} failed download${ok === 1 ? "" : "s"}`);
    if (ok < targets.length) {
      toast.error(`${targets.length - ok} download${targets.length - ok === 1 ? "" : "s"} could not be retried`, { description: firstError });
    }
  };

  const viewItems: { view: Parameters<typeof setView>[0]; label: string; icon: ReactNode }[] = [
    { view: "rules", label: t("nav.rules"), icon: <ListIcon /> },
    { view: "history", label: t("nav.history"), icon: <HistoryIcon /> },
    { view: "scheduler", label: t("nav.scheduler"), icon: <CalendarIcon /> },
    { view: "torrents", label: t("nav.torrents"), icon: <MagnetIcon /> },
  ];

  const categoryCount = (id: string) => count((d) => d.category_id === id);
  const emptyCategoryCount = listComplete ? categories.filter((c) => categoryCount(c.id) === 0 && !isFilter({ kind: "category", id: c.id })).length : 0;
  const visibleCategories = categories.filter((c) => showEmptyCats || !listComplete || categoryCount(c.id) > 0 || isFilter({ kind: "category", id: c.id }));

  return (
    <nav className="sidebar" aria-label={t("nav.downloads")}>
      <div className="side-scroll">
      <SideItem icon={<HomeIcon />} label="Home" count={counts.all} motionOn={motionOn} selected={isFilter({ kind: "all" })} onClick={() => goFilter({ kind: "all" })} />
      <SideItem icon={<DownloadIcon />} label="Downloads" count={listComplete ? counts.downloading : undefined} motionOn={motionOn} selected={isFilter({ kind: "state", state: "downloading" })} onClick={() => goFilter({ kind: "state", state: "downloading" })} />
      <SideItem icon={<ClockIcon />} label={t("nav.queued")} count={listComplete ? counts.queued : undefined} motionOn={motionOn} selected={isFilter({ kind: "state", state: "queued" })} onClick={() => goFilter({ kind: "state", state: "queued" })} />
      <SideItem icon={<CircleDashedIcon />} label={t("nav.unfinished")} count={listComplete ? counts.unfinished : undefined} motionOn={motionOn} selected={isFilter({ kind: "unfinished" })} onClick={() => goFilter({ kind: "unfinished" })} />
      <SideItem icon={<CheckCircleIcon />} label="Finished" count={listComplete ? counts.completed : undefined} motionOn={motionOn} selected={isFilter({ kind: "state", state: "completed" })} onClick={() => goFilter({ kind: "state", state: "completed" })} />
      <SideItem icon={<XIcon />} label={t("nav.failed")} count={listComplete ? counts.failed : undefined} motionOn={motionOn} selected={isFilter({ kind: "state", state: "failed" })} onClick={() => goFilter({ kind: "state", state: "failed" })} />
      {counts.failed > 0 ? (
        <button type="button" className="side-retry press" onClick={() => void retryAllFailed()}>
          <RetryIcon width={16} height={16} /> {t("nav.retry_failed")}
        </button>
      ) : null}

      {savedFilters.length > 0 ? (
        <>
          <SectionHeader label="Saved views" open={sections.saved} onToggle={() => toggleSection("saved")} />
          {sections.saved ? <>
          {[...savedFilters]
            .sort((a, b) => Number(Boolean(b.pinned)) - Number(Boolean(a.pinned)))
            .map((f) => (
              <div key={f.id} className={`side-saved ${view === "downloads" && searchQuery === f.query ? "is-on" : ""}`}>
                <button
                  type="button"
                  className="side-saved-main"
                  onClick={() => { setView("downloads"); setSidebarFilter({ kind: "all" }); setSearchQuery(f.query); }}
                >
                  <SearchIcon />
                  <span className="side-label">{f.name}</span>
                </button>
                <button
                  type="button"
                  className="side-saved-icon"
                  aria-pressed={Boolean(f.pinned)}
                  aria-label={f.pinned ? `Unpin ${f.name}` : `Pin ${f.name}`}
                  title={f.pinned ? "Unpin" : "Pin to top"}
                  onClick={() => { void toggleFilterPin(f.id).catch((e) => toast.error(errText(e))); }}
                >
                  <PinIcon filled={Boolean(f.pinned)} />
                </button>
                <button
                  type="button"
                  className="side-saved-icon"
                  aria-label={`Remove saved view ${f.name}`}
                  title="Remove"
                  onClick={() => { void removeFilter(f.id).catch((e) => toast.error(errText(e))); }}
                >
                  <TrashIcon />
                </button>
              </div>
            ))}
          </> : null}
        </>
      ) : null}

      {mode === "advanced" ? (
        <>
          <SectionHeader label={t("nav.workspace")} open={sections.workspace} onToggle={() => toggleSection("workspace")} />
          {sections.workspace ? viewItems.map((it) => (
            <SideItem
              key={it.view}
              icon={it.icon}
              label={it.label}
              motionOn={motionOn}
              selected={view === it.view}
              onClick={() => setView(it.view)}
            />
          )) : null}

          <SectionHeader label={t("nav.queues")} open={sections.queues} onToggle={() => toggleSection("queues")}>
            <button type="button" className="side-section-action" aria-label={t("nav.queues")} title={t("nav.queues")} onClick={() => setView("queues")}><SlidersIcon /></button>
          </SectionHeader>
          {sections.queues ? queues.map((q) => (
            <SideItem
              key={q.id}
              icon={<LayersIcon />}
              label={q.name}
              count={listComplete ? count((d) => d.queue_id === q.id) : undefined}
              motionOn={motionOn}
              selected={isFilter({ kind: "queue", id: q.id })}
              onClick={() => goFilter({ kind: "queue", id: q.id })}
              dragOver={dragOverId === q.id}
              {...dropHandlers(q.id, q.name)}
            />
          )) : null}
        </>
      ) : null}

      {/* Categories stay visible in every mode — they are the core
          download structure (IDM-style), not an advanced extra. */}
      <SectionHeader label={t("nav.categories")} open={sections.categories} onToggle={() => toggleSection("categories")}>
            <button
              type="button"
              className="btn btn-ghost side-add press"
              aria-label={t("nav.new_category")}
              title={t("nav.new_category")}
              onClick={() => { if (!sections.categories) toggleSection("categories"); setAddingCategory((v) => !v); }}
            >
              +
            </button>
          </SectionHeader>
          {sections.categories ? <>
          {addingCategory ? (
            <div style={{ display: "flex", gap: 4, padding: "0 8px 4px 16px" }}>
              <input
                className="input"
                style={{ height: 26 }}
                placeholder={t("nav.category_name")}
                value={categoryName}
                autoFocus
                onChange={(e) => setCategoryName(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") void submitCategory();
                  if (e.key === "Escape") setAddingCategory(false);
                }}
              />
              <button type="button" className="btn btn-sm press" onClick={() => void submitCategory()}>{t("common.add")}</button>
            </div>
          ) : null}
          {visibleCategories.map((c) => (
            <SideItem
              key={c.id}
              icon={<GridIcon />}
              label={c.name}
              count={listComplete ? count((d) => d.category_id === c.id) : undefined}
              motionOn={motionOn}
              selected={isFilter({ kind: "category", id: c.id })}
              onClick={() => goFilter({ kind: "category", id: c.id })}
              dragOver={dragOverId === `cat:${c.id}`}
              {...categoryDropHandlers(c.id)}
            />
          ))}
          {emptyCategoryCount > 0 ? (
            <button type="button" className="side-empty-toggle" aria-expanded={showEmptyCats}
              onClick={() => setShowEmptyCats((v) => { try { localStorage.setItem(EMPTY_KEY, v ? "0" : "1"); } catch { /* ignore */ } return !v; })}>
              {showEmptyCats ? "Hide empty categories" : `Show ${emptyCategoryCount} empty`}
            </button>
          ) : null}
          </> : null}

      </div>
      <div className="side-footer">
        <StorageCard />
        <SideItem
          icon={<SlidersIcon />}
          label={t("nav.settings")}
          motionOn={motionOn}
          selected={view === "settings"}
          onClick={() => setView("settings")}
        />
        <SideItem
          icon={<ChevronDownIcon style={{ transform: rail ? "rotate(-90deg)" : "rotate(90deg)" }} />}
          label={rail ? "Expand sidebar" : "Collapse sidebar"}
          motionOn={motionOn}
          selected={false}
          onClick={() => setRail((v) => { try { localStorage.setItem(RAIL_KEY, v ? "0" : "1"); } catch { /* ignore */ } return !v; })}
        />
      </div>
    </nav>
  );
}
