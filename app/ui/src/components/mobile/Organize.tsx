// Organize: named queues, weekly start-time scheduler, categories with
// folders, and routing rules — mobile UI over the same backend commands
// the desktop Queues/Rules/Scheduler/Settings views use (queue_*,
// schedule_*, category_*, rule_*). No mobile-only state: queues,
// categories and rules come from the shared store lists; schedule
// windows are fetched with schedule_list like desktop SchedulerView.
import { useCallback, useEffect, useMemo, useState } from "react";
import { toast } from "sonner";
import { formatSpeed } from "../../lib/format";
import { useStore } from "../../lib/store";
import { errText, getTransport, isTauriRuntime } from "../../lib/transport";
import type { CategoryRow, PatternType, QueueRow, RuleRow, ScheduleWindow } from "../../lib/types";
import { CalendarIcon, FolderIcon, LayersIcon, ListIcon, TrashIcon } from "../icons";
import { CardListSkeleton } from "./Skeleton";

export type OrganizeSection = "queues" | "schedule" | "categories" | "rules";

const SECTIONS: { id: OrganizeSection; label: string; Icon: typeof ListIcon }[] = [
  { id: "queues", label: "Queues", Icon: ListIcon },
  { id: "schedule", label: "Schedule", Icon: CalendarIcon },
  { id: "categories", label: "Categories", Icon: FolderIcon },
  { id: "rules", label: "Rules", Icon: LayersIcon },
];

const ACTIVE = new Set(["queued", "probing", "downloading", "merging", "verifying"]);
const DAYS = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];
const WEEK = 10080;

function Switch({ label, checked, disabled, onToggle }: {
  label: string; checked: boolean; disabled?: boolean; onToggle: () => void;
}) {
  return (
    <button type="button" className={checked ? "m-switch m-switch-on" : "m-switch"}
      role="switch" aria-checked={checked} aria-label={label} disabled={disabled}
      onClick={onToggle}>
      <span />
    </button>
  );
}

/** Chip radiogroup for a numeric limit; a non-preset current value (set
 *  on desktop) stays visible and selected instead of being hidden. */
function LimitChips({ label, value, presets, disabled, onPick }: {
  label: string; value: number; presets: [string, number][];
  disabled?: boolean; onPick: (v: number) => void;
}) {
  const options = presets.some(([, v]) => v === value)
    ? presets
    : [...presets, [`${formatSpeed(value)} (current)`, value] as [string, number]];
  return (
    <div className="m-chip-row" role="radiogroup" aria-label={label}>
      {options.map(([text, v]) => (
        <button key={`${text}-${v}`} type="button" role="radio" aria-checked={value === v}
          className={value === v ? "m-chip m-chip-on" : "m-chip"} disabled={disabled}
          onClick={() => { if (v !== value) onPick(v); }}>
          {text}
        </button>
      ))}
    </div>
  );
}

const PARALLEL_PRESETS: [string, number][] = [
  ["Unlimited", 0], ["1", 1], ["2", 2], ["3", 3], ["4", 4], ["6", 6], ["8", 8],
];
const SPEED_PRESETS: [string, number][] = [
  ["Unlimited", 0],
  ["1 MB/s", 1024 * 1024], ["5 MB/s", 5 * 1024 * 1024],
  ["10 MB/s", 10 * 1024 * 1024], ["25 MB/s", 25 * 1024 * 1024],
];

/* ---------------- Queues ---------------- */

function QueueCard({ q, isDefault, total, active }: {
  q: QueueRow; isDefault: boolean; total: number; active: number;
}) {
  const refreshLists = useStore((s) => s.refreshLists);
  const askConfirm = useStore((s) => s.askConfirm);
  const [busy, setBusy] = useState(false);
  const run = async (cmd: string, params: Record<string, unknown>) => {
    if (busy) return;
    setBusy(true);
    try {
      await getTransport().command(cmd, params);
      await refreshLists();
    } catch (e) { toast.error(errText(e)); }
    finally { setBusy(false); }
  };
  return (
    <section className="m-panel" aria-label={`Queue ${q.name}`}>
      <div className="m-org-head">
        <div className="m-org-head-main">
          <h3 className="m-org-name">{q.name}{isDefault ? " · Default" : ""}</h3>
          <p className="m-note">
            {total} download{total === 1 ? "" : "s"}
            {active > 0 ? ` · ${active} active` : ""}
          </p>
        </div>
        {!isDefault && (
          <button type="button" className="m-icon-btn" aria-label={`Delete queue ${q.name}`}
            disabled={busy}
            onClick={() => askConfirm({
              title: "Delete queue?",
              body: "Assigned downloads move to the default queue. Queue-specific schedule and bandwidth windows are deleted, and queue references in rules and sites are cleared. Active downloads and managed torrents can prevent deletion. This cannot be undone.",
              confirmLabel: "Delete queue", danger: true,
              onConfirm: () => void run("queue_delete", { id: q.id }),
            })}>
            <TrashIcon width={18} height={18} />
          </button>
        )}
      </div>
      <p className="m-setting-label">Max parallel in this queue</p>
      <LimitChips label={`Max parallel for ${q.name}`} value={q.parallel_limit}
        presets={PARALLEL_PRESETS} disabled={busy}
        onPick={(n) => void run("queue_set_parallel", { id: q.id, parallel_limit: n })} />
      <p className="m-setting-label">Shared speed limit</p>
      <p className="m-note">Direct downloads only; the global limit still applies on top.</p>
      <LimitChips label={`Speed limit for ${q.name}`} value={q.speed_limit_bps}
        presets={SPEED_PRESETS} disabled={busy}
        onPick={(n) => void run("queue_set_speed_limit", { id: q.id, speed_limit_bps: n })} />
    </section>
  );
}

function QueuesSection() {
  const queues = useStore((s) => s.queues);
  const downloads = useStore((s) => s.downloads);
  const refreshLists = useStore((s) => s.refreshLists);
  const [name, setName] = useState("");
  const [parallel, setParallel] = useState(0);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const counts = useMemo(() => {
    const map = new Map<string, { total: number; active: number }>();
    for (const d of downloads) {
      const row = map.get(d.queue_id) ?? { total: 0, active: 0 };
      row.total += 1;
      if (ACTIVE.has(d.state)) row.active += 1;
      map.set(d.queue_id, row);
    }
    return map;
  }, [downloads]);

  const create = async () => {
    const trimmed = name.trim();
    if (!trimmed || busy) return;
    setBusy(true); setError("");
    try {
      await getTransport().command("queue_create", { name: trimmed, parallel_limit: parallel });
      setName(""); setParallel(0);
      await refreshLists();
      toast.success("Queue created");
    } catch (e) {
      setError(`${errText(e)} Check the queue list before retrying if the outcome is unknown.`);
    } finally { setBusy(false); }
  };

  return (
    <>
      <p className="m-note">
        Named queues run downloads under their own parallel and speed limits.
        Pick a queue when adding a download, or move one from its details
        (pause it first). Schedule windows can target a single queue.
      </p>
      <section className="m-panel">
        <h3 className="m-panel-title">New queue</h3>
        <label className="m-field">
          <span>Queue name</span>
          <span className="m-input-row">
            <input value={name} maxLength={128} placeholder="Night queue"
              autoCapitalize="words" disabled={busy}
              onChange={(e) => { setName(e.target.value); setError(""); }} />
          </span>
        </label>
        <p className="m-setting-label">Max parallel</p>
        <LimitChips label="Max parallel for the new queue" value={parallel}
          presets={PARALLEL_PRESETS} disabled={busy} onPick={setParallel} />
        {error && <p className="m-error" role="alert">{error}</p>}
        <button type="button" className="m-btn m-btn-primary m-btn-block"
          disabled={busy || !name.trim()} onClick={() => void create()}>
          {busy ? "Creating…" : "Create queue"}
        </button>
      </section>
      {queues.length === 0 ? (
        <p className="m-empty" role="status">No queues loaded yet.</p>
      ) : queues.map((q, i) => (
        <QueueCard key={q.id} q={q} isDefault={i === 0}
          total={counts.get(q.id)?.total ?? 0} active={counts.get(q.id)?.active ?? 0} />
      ))}
    </>
  );
}

/* ---------------- Scheduler ---------------- */

function timeMinutes(value: string): number | null {
  const m = /^(\d{2}):(\d{2})$/.exec(value);
  if (!m) return null;
  const h = Number(m[1]); const min = Number(m[2]);
  return h < 24 && min < 60 ? h * 60 + min : null;
}
function describeMinute(minute: number): string {
  const day = Math.floor(minute / 1440) % 7;
  const t = minute % 1440;
  return `${DAYS[day]} ${String(Math.floor(t / 60)).padStart(2, "0")}:${String(t % 60).padStart(2, "0")}`;
}
function describeWindow(row: ScheduleWindow): string {
  const end = (row.window.start + row.window.duration) % WEEK;
  return `${describeMinute(row.window.start)} → ${describeMinute(end)}${row.window.duration === WEEK ? " (full week)" : ""}`;
}

function ScheduleSection() {
  const queues = useStore((s) => s.queues);
  const askConfirm = useStore((s) => s.askConfirm);
  const [rows, setRows] = useState<ScheduleWindow[]>([]);
  const [status, setStatus] = useState<"loading" | "ready" | "unavailable">("loading");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [scope, setScope] = useState("__global__");
  const [days, setDays] = useState<boolean[]>([true, true, true, true, true, true, true]);
  const [startTime, setStartTime] = useState("22:00");
  const [endTime, setEndTime] = useState("06:00");

  const refresh = useCallback(async () => {
    if (!isTauriRuntime()) { setStatus("unavailable"); return; }
    try {
      const result = await getTransport().command<{ items: ScheduleWindow[] }>("schedule_list");
      setRows(Array.isArray(result.items) ? result.items : []);
      setStatus("ready");
    } catch (e) { setStatus("unavailable"); setError(errText(e)); }
  }, []);
  useEffect(() => { void refresh(); }, [refresh]);

  const scopeName = (id: string | null) =>
    id === null ? "All queues" : queues.find((q) => q.id === id)?.name ?? "Unknown queue";

  const create = async () => {
    const a = timeMinutes(startTime); const b = timeMinutes(endTime);
    if (busy) return;
    if (a === null || b === null) { setError("Enter valid start and end times."); return; }
    if (a === b) { setError("Start and end must differ. For no time restriction, remove or disable the window."); return; }
    const picked = days.flatMap((on, i) => (on ? [i] : []));
    if (picked.length === 0) { setError("Pick at least one day."); return; }
    // End at or before start runs into the next day (e.g. 22:00 → 06:00).
    const duration = (b - a + 1440) % 1440;
    setBusy(true); setError("");
    let added = 0; const failures: string[] = [];
    for (const day of picked) {
      try {
        await getTransport().command("schedule_create", {
          start: day * 1440 + a, duration,
          queue_id: scope === "__global__" ? null : scope, enabled: true,
        });
        added += 1;
      } catch (e) { failures.push(errText(e)); }
    }
    setBusy(false);
    await refresh();
    if (added > 0) toast.success(`${added} start window${added === 1 ? "" : "s"} added`);
    if (failures.length > 0) {
      setError(`${failures.length} window(s) could not be added: ${failures[0]}`);
    }
  };

  const change = async (cmd: string, row: ScheduleWindow, enabled?: boolean) => {
    if (busy) return;
    setBusy(true); setError("");
    try {
      await getTransport().command(cmd, { id: row.id, ...(enabled === undefined ? {} : { enabled }) });
      await refresh();
    } catch (e) { setError(errText(e)); }
    finally { setBusy(false); }
  };
  // Disabling/deleting the last enabled window for a scope makes it
  // unrestricted — queued downloads may start at once (desktop parity).
  const confirmRelease = (row: ScheduleWindow, action: "disable" | "delete") => {
    const run = () => void change(
      action === "delete" ? "schedule_delete" : "schedule_set_enabled",
      row, action === "disable" ? false : undefined);
    if (!row.enabled) { run(); return; }
    askConfirm({
      title: action === "delete" ? "Delete start window?" : "Disable start window?",
      body: "If this is the last enabled window for its scope, queued downloads may start immediately, subject to other limits.",
      confirmLabel: action === "delete" ? "Delete window" : "Disable window",
      danger: action === "delete", onConfirm: run,
    });
  };

  const overnight = (timeMinutes(endTime) ?? 0) <= (timeMinutes(startTime) ?? 0)
    && startTime !== endTime;

  return (
    <>
      <p className="m-note">
        Choose when queued downloads may start, in this device's local time.
        Getrix must be running. Running downloads continue when a window
        ends. With no enabled window a scope is unrestricted; global and
        queue windows must both allow a start.
      </p>
      <section className="m-panel">
        <h3 className="m-panel-title">Add start windows</h3>
        <label className="m-field">
          <span>Applies to</span>
          <select className="m-select" value={scope} disabled={busy}
            onChange={(e) => setScope(e.target.value)}>
            <option value="__global__">All queues</option>
            {queues.map((q) => <option key={q.id} value={q.id}>{q.name}</option>)}
          </select>
        </label>
        <p className="m-setting-label">Days</p>
        <div className="m-chip-row" role="group" aria-label="Days the window starts on">
          {DAYS.map((day, i) => (
            <button key={day} type="button" aria-pressed={days[i]}
              className={days[i] ? "m-chip m-chip-on" : "m-chip"} disabled={busy}
              onClick={() => setDays((prev) => prev.map((v, j) => (j === i ? !v : v)))}>
              {day.slice(0, 3)}
            </button>
          ))}
        </div>
        <div className="m-org-times">
          <label className="m-field">
            <span>Start</span>
            <input className="m-select mono" type="time" value={startTime} disabled={busy}
              onChange={(e) => { setStartTime(e.target.value); setError(""); }} />
          </label>
          <label className="m-field">
            <span>End{overnight ? " (next day)" : ""}</span>
            <input className="m-select mono" type="time" value={endTime} disabled={busy}
              onChange={(e) => { setEndTime(e.target.value); setError(""); }} />
          </label>
        </div>
        <p className="m-note">
          One window per selected day, enabled immediately
          {overnight ? "; the end time falls on the following day" : ""}.
        </p>
        {error && <p className="m-error" role="alert">{error}</p>}
        <button type="button" className="m-btn m-btn-primary m-btn-block"
          disabled={busy || status !== "ready"} onClick={() => void create()}>
          {busy ? "Adding…" : "Add window(s)"}
        </button>
      </section>

      <h3 className="m-section-title">Saved windows</h3>
      {status === "loading" ? (
        <CardListSkeleton label="Loading schedule" count={2} />
      ) : status === "unavailable" ? (
        <div className="m-empty" role="status">
          <p>Schedule is unavailable right now.</p>
          <button type="button" className="m-btn" onClick={() => void refresh()}>Retry</button>
        </div>
      ) : rows.length === 0 ? (
        <p className="m-empty">No start windows — downloads may start at any time.</p>
      ) : (
        <div className="m-card-list">
          {rows.map((row) => (
            <article key={row.id} className="m-card m-card-static">
              <div className="m-org-head">
                <div className="m-org-head-main">
                  <p className="m-card-name">{scopeName(row.queue_id)}</p>
                  <p className="m-card-sub mono">{describeWindow(row)}</p>
                  <p className="m-note">{row.enabled ? "Enabled" : "Disabled"}</p>
                </div>
                <Switch label={`Enable ${scopeName(row.queue_id)} ${describeWindow(row)}`}
                  checked={row.enabled} disabled={busy}
                  onToggle={() => (row.enabled
                    ? confirmRelease(row, "disable")
                    : void change("schedule_set_enabled", row, true))} />
                <button type="button" className="m-icon-btn" disabled={busy}
                  aria-label={`Delete ${scopeName(row.queue_id)} ${describeWindow(row)}`}
                  onClick={() => confirmRelease(row, "delete")}>
                  <TrashIcon width={18} height={18} />
                </button>
              </div>
            </article>
          ))}
        </div>
      )}
    </>
  );
}

/* ---------------- Categories ---------------- */

function CategoryCard({ c, count, defaultFolder }: {
  c: CategoryRow; count: number; defaultFolder: string | undefined;
}) {
  const refreshLists = useStore((s) => s.refreshLists);
  const askConfirm = useStore((s) => s.askConfirm);
  const [name, setName] = useState(c.name);
  const [folder, setFolder] = useState(c.save_path ?? "");
  const [busy, setBusy] = useState(false);
  useEffect(() => { setName(c.name); setFolder(c.save_path ?? ""); }, [c.name, c.save_path]);
  const dirty = name.trim() !== c.name || folder.trim() !== (c.save_path ?? "");

  const save = async () => {
    if (busy || !dirty || !name.trim()) return;
    setBusy(true);
    try {
      // save_path: "" clears the folder back to <download folder>/<name>.
      await getTransport().command("category_update", {
        id: c.id, name: name.trim(), save_path: folder.trim(),
      });
      await refreshLists();
      toast.success("Category saved");
    } catch (e) { toast.error(errText(e)); }
    finally { setBusy(false); }
  };
  const remove = async () => {
    if (busy) return;
    setBusy(true);
    try {
      await getTransport().command("category_delete", { id: c.id });
      await refreshLists();
    } catch (e) { toast.error(errText(e)); }
    finally { setBusy(false); }
  };

  return (
    <section className="m-panel" aria-label={`Category ${c.name}`}>
      <div className="m-org-head">
        <div className="m-org-head-main">
          <h3 className="m-org-name">{c.name}</h3>
          <p className="m-note">{count} download{count === 1 ? "" : "s"}</p>
        </div>
        <button type="button" className="m-icon-btn" aria-label={`Delete category ${c.name}`}
          disabled={busy}
          onClick={() => askConfirm({
            title: "Delete category?",
            body: `"${c.name}" will be deleted. Downloads keep their files and simply lose the category. Rules pointing at it lose that target.`,
            confirmLabel: "Delete category", danger: true,
            onConfirm: () => void remove(),
          })}>
          <TrashIcon width={18} height={18} />
        </button>
      </div>
      <label className="m-field">
        <span>Name</span>
        <span className="m-input-row">
          <input value={name} maxLength={128} disabled={busy}
            onChange={(e) => setName(e.target.value)} />
        </span>
      </label>
      <label className="m-field">
        <span>Folder (blank = download folder / {c.name})</span>
        <span className="m-input-row">
          <input value={folder} disabled={busy} autoCapitalize="off" autoCorrect="off"
            className="mono"
            placeholder={defaultFolder ? `${defaultFolder}/${c.name}` : `…/${c.name}`}
            onChange={(e) => setFolder(e.target.value)} />
        </span>
      </label>
      {dirty && (
        <button type="button" className="m-btn m-btn-primary m-btn-block"
          disabled={busy || !name.trim()} onClick={() => void save()}>
          {busy ? "Saving…" : "Save category"}
        </button>
      )}
    </section>
  );
}

function CategoriesSection() {
  const categories = useStore((s) => s.categories);
  const downloads = useStore((s) => s.downloads);
  const defaultFolder = useStore((s) => s.settings?.default_save_path);
  const refreshLists = useStore((s) => s.refreshLists);
  const [name, setName] = useState("");
  const [folder, setFolder] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const counts = useMemo(() => {
    const map = new Map<string, number>();
    for (const d of downloads) {
      if (d.category_id) map.set(d.category_id, (map.get(d.category_id) ?? 0) + 1);
    }
    return map;
  }, [downloads]);

  const create = async () => {
    const trimmed = name.trim();
    if (!trimmed || busy) return;
    setBusy(true); setError("");
    try {
      const path = folder.trim();
      await getTransport().command("category_create",
        path ? { name: trimmed, save_path: path } : { name: trimmed });
      setName(""); setFolder("");
      await refreshLists();
      toast.success("Category created");
    } catch (e) {
      setError(`${errText(e)} Check the category list before retrying if the outcome is unknown.`);
    } finally { setBusy(false); }
  };

  return (
    <>
      <p className="m-note">
        Files land in the download folder / category, unless the category
        has its own folder. New downloads are auto-assigned by file type,
        and rules can route them too; you can also pick a category when
        adding or from a download's details. Folder changes apply to new
        downloads. There's no system folder picker yet, so folders are
        typed paths.
      </p>
      <section className="m-panel">
        <h3 className="m-panel-title">New category</h3>
        <label className="m-field">
          <span>Category name</span>
          <span className="m-input-row">
            <input value={name} maxLength={128} placeholder="Documents"
              autoCapitalize="words" disabled={busy}
              onChange={(e) => { setName(e.target.value); setError(""); }} />
          </span>
        </label>
        <label className="m-field">
          <span>Folder path (optional)</span>
          <span className="m-input-row">
            <input value={folder} disabled={busy} autoCapitalize="off" autoCorrect="off"
              className="mono" placeholder="Leave blank for the default subfolder"
              onChange={(e) => setFolder(e.target.value)} />
          </span>
        </label>
        {error && <p className="m-error" role="alert">{error}</p>}
        <button type="button" className="m-btn m-btn-primary m-btn-block"
          disabled={busy || !name.trim()} onClick={() => void create()}>
          {busy ? "Creating…" : "Create category"}
        </button>
      </section>
      {categories.length === 0 ? (
        <p className="m-empty" role="status">No categories yet. Create one above.</p>
      ) : categories.map((c) => (
        <CategoryCard key={c.id} c={c} count={counts.get(c.id) ?? 0}
          defaultFolder={defaultFolder} />
      ))}
    </>
  );
}

/* ---------------- Rules ---------------- */

const PATTERN_TYPES: { value: PatternType; label: string; hint: string }[] = [
  { value: "extension", label: "Extension", hint: "iso" },
  { value: "host_suffix", label: "Host suffix", hint: "github.com" },
  { value: "host_contains", label: "Host contains", hint: "cdn-" },
  { value: "url_contains", label: "URL contains", hint: "/releases/" },
];

function RulesSection() {
  const rules = useStore((s) => s.rules);
  const categories = useStore((s) => s.categories);
  const queues = useStore((s) => s.queues);
  const refreshLists = useStore((s) => s.refreshLists);
  const askConfirm = useStore((s) => s.askConfirm);
  const [name, setName] = useState("");
  const [type, setType] = useState<PatternType>("extension");
  const [pattern, setPattern] = useState("");
  const [categoryId, setCategoryId] = useState("__none__");
  const [queueId, setQueueId] = useState("__none__");
  const [enabled, setEnabled] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");

  const create = async () => {
    if (!name.trim() || !pattern.trim() || busy) return;
    if (categoryId === "__none__" && queueId === "__none__") {
      setError("Pick a category, a queue, or both for matching downloads to land in.");
      return;
    }
    setBusy(true); setError("");
    try {
      await getTransport().command("rule_create", {
        name: name.trim(), pattern_type: type, pattern: pattern.trim(),
        ...(categoryId === "__none__" ? {} : { category_id: categoryId }),
        ...(queueId === "__none__" ? {} : { queue_id: queueId }),
        enabled,
      });
      setName(""); setPattern("");
      await refreshLists();
      toast.success("Rule created");
    } catch (e) {
      setError(`${errText(e)} Check the rule list before retrying if the outcome is unknown.`);
    } finally { setBusy(false); }
  };
  const run = async (cmd: string, params: Record<string, unknown>) => {
    if (busy) return;
    setBusy(true);
    try {
      await getTransport().command(cmd, params);
      await refreshLists();
    } catch (e) { toast.error(errText(e)); }
    finally { setBusy(false); }
  };
  const targetName = (r: RuleRow) => {
    const parts: string[] = [];
    if (r.category_id) parts.push(categories.find((c) => c.id === r.category_id)?.name ?? "Unknown category");
    if (r.queue_id) parts.push(`${queues.find((q) => q.id === r.queue_id)?.name ?? "Unknown queue"} queue`);
    return parts.length ? parts.join(" · ") : "No target";
  };

  return (
    <>
      <p className="m-note">
        Rules route matching new downloads to a category and/or queue.
        Site rules win, then rules, then defaults. Existing downloads
        aren't moved.
      </p>
      <section className="m-panel">
        <h3 className="m-panel-title">New rule</h3>
        <label className="m-field">
          <span>Rule name</span>
          <span className="m-input-row">
            <input value={name} placeholder="ISOs to ISO folder" disabled={busy}
              onChange={(e) => { setName(e.target.value); setError(""); }} />
          </span>
        </label>
        <div className="m-org-times">
          <label className="m-field">
            <span>Match</span>
            <select className="m-select" value={type} disabled={busy}
              onChange={(e) => setType(e.target.value as PatternType)}>
              {PATTERN_TYPES.map((p) => <option key={p.value} value={p.value}>{p.label}</option>)}
            </select>
          </label>
          <label className="m-field">
            <span>Pattern</span>
            <span className="m-input-row">
              <input value={pattern} disabled={busy} autoCapitalize="off" autoCorrect="off"
                className="mono"
                placeholder={PATTERN_TYPES.find((p) => p.value === type)?.hint}
                onChange={(e) => { setPattern(e.target.value); setError(""); }} />
            </span>
          </label>
        </div>
        <div className="m-org-times">
          <label className="m-field">
            <span>Category</span>
            <select className="m-select" value={categoryId} disabled={busy}
              onChange={(e) => { setCategoryId(e.target.value); setError(""); }}>
              <option value="__none__">None</option>
              {categories.map((c) => <option key={c.id} value={c.id}>{c.name}</option>)}
            </select>
          </label>
          <label className="m-field">
            <span>Queue</span>
            <select className="m-select" value={queueId} disabled={busy}
              onChange={(e) => { setQueueId(e.target.value); setError(""); }}>
              <option value="__none__">None</option>
              {queues.map((q) => <option key={q.id} value={q.id}>{q.name}</option>)}
            </select>
          </label>
        </div>
        <div className="m-setting-row">
          <div>
            <p>Enabled</p>
            <p className="m-note">Apply to new downloads right away.</p>
          </div>
          <Switch label="Enable the new rule" checked={enabled} disabled={busy}
            onToggle={() => setEnabled((v) => !v)} />
        </div>
        {error && <p className="m-error" role="alert">{error}</p>}
        <button type="button" className="m-btn m-btn-primary m-btn-block"
          disabled={busy || !name.trim() || !pattern.trim()} onClick={() => void create()}>
          {busy ? "Creating…" : "Create rule"}
        </button>
      </section>

      <h3 className="m-section-title">Your rules</h3>
      {rules.length === 0 ? (
        <p className="m-empty">No rules yet. Create one above to route downloads automatically.</p>
      ) : (
        <div className="m-card-list">
          {rules.map((r) => (
            <article key={r.id} className="m-card m-card-static">
              <div className="m-org-head">
                <div className="m-org-head-main">
                  <p className="m-card-name">{r.name}</p>
                  <p className="m-card-sub mono">
                    {PATTERN_TYPES.find((p) => p.value === r.pattern_type)?.label ?? r.pattern_type}
                    {": "}{r.pattern}
                  </p>
                  <p className="m-note">→ {targetName(r)}{r.enabled ? "" : " · Disabled"}</p>
                </div>
                <Switch label={`Enable rule ${r.name}`} checked={r.enabled} disabled={busy}
                  onToggle={() => void run("rule_set_enabled", { id: r.id, enabled: !r.enabled })} />
                <button type="button" className="m-icon-btn" disabled={busy}
                  aria-label={`Delete rule ${r.name}`}
                  onClick={() => askConfirm({
                    title: "Delete rule?",
                    body: "This rule will no longer route future downloads. Existing downloads are not removed. This cannot be undone.",
                    confirmLabel: "Delete rule", danger: true,
                    onConfirm: () => void run("rule_delete", { id: r.id }),
                  })}>
                  <TrashIcon width={18} height={18} />
                </button>
              </div>
            </article>
          ))}
        </div>
      )}
    </>
  );
}

/* ---------------- Shell ---------------- */

export function OrganizeView({ initialSection }: { initialSection: OrganizeSection }) {
  const [section, setSection] = useState<OrganizeSection>(initialSection);
  const listsStatus = useStore((s) => s.listsStatus);
  const refreshLists = useStore((s) => s.refreshLists);
  useEffect(() => { void refreshLists(); }, [refreshLists]);

  return (
    <>
      <div className="m-segmented m-org-segments" role="tablist" aria-label="Organize section">
        {SECTIONS.map(({ id, label, Icon }) => (
          <button key={id} type="button" role="tab" aria-selected={section === id}
            className={section === id ? "m-seg m-seg-on" : "m-seg"}
            onClick={() => setSection(id)}>
            <Icon width={16} height={16} /> {label}
          </button>
        ))}
      </div>
      {listsStatus === "unavailable" && section !== "schedule" && (
        <div className="m-banner" role="status">
          <span className="m-clipboard-url">Queues, categories and rules are unavailable right now.</span>
          <button type="button" className="m-btn m-btn-small"
            onClick={() => void refreshLists()}>Retry</button>
        </div>
      )}
      {listsStatus === "loading" && section !== "schedule" && (
        <CardListSkeleton label="Loading queues, categories and rules" count={2} />
      )}
      {section === "queues" && <QueuesSection />}
      {section === "schedule" && <ScheduleSection />}
      {section === "categories" && <CategoriesSection />}
      {section === "rules" && <RulesSection />}
    </>
  );
}
