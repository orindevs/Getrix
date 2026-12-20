import * as Switch from "@radix-ui/react-switch";
import { useCallback, useEffect, useRef, useState } from "react";
import type { PointerEvent as ReactPointerEvent } from "react";
import { toast } from "sonner";
import { useStore } from "../lib/store";
import { errText, getTransport } from "../lib/transport";
import type { ScheduleWindow } from "../lib/types";
import { Button } from "./Button";
import { BandwidthProfiles } from "./BandwidthProfiles";
import { TrashIcon } from "./icons";
import { useTranslation } from "react-i18next";

const DAYS = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];
const WEEK = 10080;
const GLOBAL = "__global__";
const SNAP = 15;
type DragDraft = { pointer: number; day: number; start: number; top: number; height: number; track: HTMLElement; preview: HTMLElement };
function minuteAt(clientY: number, top: number, height: number): number {
  return Math.max(0, Math.min(1440, Math.round((clientY - top) / height * 1440 / SNAP) * SNAP));
}
function formatTime(minute: number): string {
  const t = minute % 1440;
  return `${String(Math.floor(t / 60)).padStart(2, "0")}:${String(t % 60).padStart(2, "0")}`;
}

function timeMinutes(value: string): number | null {
  const m = /^(\d{2}):(\d{2})$/.exec(value);
  if (!m) return null;
  const h = Number(m[1]), min = Number(m[2]);
  return h < 24 && min < 60 ? h * 60 + min : null;
}
function describeMinute(minute: number): string {
  const day = Math.floor(minute / 1440);
  const time = minute % 1440;
  return `${DAYS[day]} ${String(Math.floor(time / 60)).padStart(2, "0")}:${String(time % 60).padStart(2, "0")}`;
}
function describeWindow(row: ScheduleWindow): string {
  const end = (row.window.start + row.window.duration) % WEEK;
  return `${describeMinute(row.window.start)} to ${describeMinute(end)}${row.window.duration === WEEK ? " (full week)" : ""}`;
}
// Split wraparound windows into daily pieces for a compact visual overview.
function pieces(row: ScheduleWindow, day: number): { top: number; height: number; key: string }[] {
  const out = [];
  const dayStart = day * 1440;
  for (const shift of [-WEEK, 0]) {
    const a = Math.max(row.window.start + shift, dayStart);
    const b = Math.min(row.window.start + row.window.duration + shift, dayStart + 1440);
    if (b > a) out.push({ top: (a - dayStart) / 1440 * 100, height: (b - a) / 1440 * 100, key: `${row.id}-${shift}` });
  }
  return out;
}

export function SchedulerView() {
  const { t } = useTranslation();
  const queues = useStore((s) => s.queues);
  const askConfirm = useStore((s) => s.askConfirm);
  const [rows, setRows] = useState<ScheduleWindow[]>([]);
  const [loading, setLoading] = useState(true);
  const [loadFailed, setLoadFailed] = useState(false);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [scope, setScope] = useState(GLOBAL);
  const [startDay, setStartDay] = useState("0");
  const [endDay, setEndDay] = useState("1");
  const [startTime, setStartTime] = useState("22:00");
  const [endTime, setEndTime] = useState("06:00");
  const [draftNotice, setDraftNotice] = useState("");
  const dragging = useRef<DragDraft | null>(null);

  const cancelDrag = useCallback(() => {
    const draft = dragging.current;
    if (!draft) return;
    dragging.current = null;
    draft.preview.style.visibility = "hidden";
    if (draft.track.hasPointerCapture(draft.pointer)) draft.track.releasePointerCapture(draft.pointer);
  }, []);
  useEffect(() => {
    const key = (event: KeyboardEvent) => { if (event.key === "Escape") cancelDrag(); };
    window.addEventListener("keydown", key);
    return () => { window.removeEventListener("keydown", key); cancelDrag(); };
  }, [cancelDrag]);
  const startDrag = (event: ReactPointerEvent<HTMLDivElement>, day: number) => {
    if (busy || loading || loadFailed || !event.isPrimary || event.button !== 0) return;
    const track = event.currentTarget;
    const rect = track.getBoundingClientRect();
    const preview = track.querySelector<HTMLElement>(".scheduler-draft");
    if (!preview || rect.height <= 0) return;
    cancelDrag();
    dragging.current = { pointer: event.pointerId, day, start: minuteAt(event.clientY, rect.top, rect.height), top: rect.top, height: rect.height, track, preview };
    track.setPointerCapture(event.pointerId);
    event.preventDefault();
  };
  const moveDrag = (event: ReactPointerEvent<HTMLDivElement>) => {
    const draft = dragging.current;
    if (!draft || event.pointerId !== draft.pointer) return;
    const end = minuteAt(event.clientY, draft.top, draft.height);
    const first = Math.min(draft.start, end), last = Math.max(draft.start, end);
    draft.preview.style.transform = `translateY(${first / 1440 * draft.height}px) scaleY(${(last - first) / 1440})`;
    draft.preview.style.visibility = first === last ? "hidden" : "visible";
  };
  const finishDrag = (event: ReactPointerEvent<HTMLDivElement>) => {
    const draft = dragging.current;
    if (!draft || event.pointerId !== draft.pointer) return;
    const end = minuteAt(event.clientY, draft.top, draft.height);
    const first = Math.min(draft.start, end), last = Math.max(draft.start, end);
    cancelDrag();
    if (first === last) return;
    const finishDay = (draft.day + (last === 1440 ? 1 : 0)) % 7;
    setStartDay(String(draft.day)); setStartTime(formatTime(first));
    setEndDay(String(finishDay)); setEndTime(formatTime(last));
    setError("");
    setDraftNotice(`Draft: ${DAYS[draft.day]} ${formatTime(first)} to ${DAYS[finishDay]} ${formatTime(last)}. Review it and select Add window.`);
  };

  const refresh = useCallback(async () => {
    try {
      const result = await getTransport().command<{ items: ScheduleWindow[] }>("schedule_list");
      setRows(result.items);
      setLoadFailed(false);
      setError("");
    } catch (e) { setLoadFailed(true); setError(errText(e)); }
    finally { setLoading(false); }
  }, []);
  useEffect(() => { void refresh(); }, [refresh]);

  const create = async () => {
    const a = timeMinutes(startTime), b = timeMinutes(endTime);
    if (a === null || b === null) { setError("Enter valid start and end times."); return; }
    const start = Number(startDay) * 1440 + a;
    const end = Number(endDay) * 1440 + b;
    const duration = (end - start + WEEK) % WEEK;
    if (duration === 0) { setError("Start and end must differ. For an unrestricted week, remove or disable the window."); return; }
    setBusy(true);
    try {
      await getTransport().command("schedule_create", { start, duration, queue_id: scope === GLOBAL ? null : scope, enabled: true });
      await refresh();
      setDraftNotice("");
      toast.success("Start window added");
    } catch (e) { setError(errText(e)); }
    finally { setBusy(false); }
  };
  const change = async (cmd: string, row: ScheduleWindow, enabled?: boolean) => {
    setBusy(true);
    try {
      await getTransport().command(cmd, { id: row.id, ...(enabled === undefined ? {} : { enabled }) });
      await refresh();
    } catch (e) { setError(errText(e)); }
    finally { setBusy(false); }
  };
  const confirmRelease = (row: ScheduleWindow, action: "disable" | "delete") => {
    const run = () => { void change(action === "delete" ? "schedule_delete" : "schedule_set_enabled", row, action === "disable" ? false : undefined); };
    if (!row.enabled) { run(); return; }
    askConfirm({ title: action === "delete" ? "Delete start window?" : "Disable start window?", body: "If this is the last enabled window for its scope, queued downloads may start immediately, subject to other limits.", confirmLabel: action === "delete" ? "Delete window" : "Disable window", danger: action === "delete", onConfirm: run });
  };
  const scopeName = (id: string | null) => id === null ? "All queues" : queues.find((q) => q.id === id)?.name ?? "Unknown queue";

  return (
    <div className="list-view scheduler-view">
      <h1 className="set-title">Scheduler</h1>
      <p className="set-sub">Choose when queued downloads may start. Running downloads continue when a window ends.</p>
      <p className="muted-note">Times use this computer’s local clock. Getrix must be running. With no enabled window, that scope is unrestricted. Global and queue windows must both allow a start.</p>
      <h2 className="scheduler-heading">Add a start window</h2>
      <div className="create-bar scheduler-form" role="group" aria-label="Create a start window" aria-describedby="schedule-input-help">
        <div className="field"><label className="field-label" htmlFor="schedule-scope">{t("scheduler.applies_to")}</label>
          <select id="schedule-scope" className="input" value={scope} onChange={(e) => { setScope(e.target.value); setDraftNotice(""); }}><option value={GLOBAL}>{t("scheduler.all_queues")}</option>{queues.map((q) => <option key={q.id} value={q.id}>{q.name}</option>)}</select>
        </div>
        <div className="field"><label className="field-label" htmlFor="schedule-start-day">{t("scheduler.start_day")}</label><select id="schedule-start-day" className="input" value={startDay} onChange={(e) => { setStartDay(e.target.value); setDraftNotice(""); }}>{DAYS.map((d, i) => <option key={d} value={i}>{d}</option>)}</select></div>
        <div className="field"><label className="field-label" htmlFor="schedule-start-time">{t("scheduler.start_time")}</label><input id="schedule-start-time" className="input mono" type="time" value={startTime} onChange={(e) => { setStartTime(e.target.value); setDraftNotice(""); }} /></div>
        <div className="field"><label className="field-label" htmlFor="schedule-end-day">{t("scheduler.end_day")}</label><select id="schedule-end-day" className="input" value={endDay} onChange={(e) => { setEndDay(e.target.value); setDraftNotice(""); }}>{DAYS.map((d, i) => <option key={d} value={i}>{d}</option>)}</select></div>
        <div className="field"><label className="field-label" htmlFor="schedule-end-time">{t("scheduler.end_time")}</label><input id="schedule-end-time" className="input mono" type="time" value={endTime} onChange={(e) => { setEndTime(e.target.value); setDraftNotice(""); }} /></div>
        <Button variant="primary" disabled={busy || loading || loadFailed} onClick={() => void create()}>{t("scheduler.add_window")}</Button>
      </div>
      <p className="muted-note">An end earlier in the week means the window wraps into the following week. New windows are enabled immediately.</p>
      {error ? <div className="inline-result is-error scheduler-error" role="alert">{error} <Button size="sm" variant="ghost" onClick={() => { setError(""); void refresh(); }}>{t("common.retry")}</Button></div> : null}
      <h2 className="scheduler-heading">{t("scheduler.weekly")}</h2>
      <p id="schedule-input-help" className="muted-note">Drag within a day to draft a start window in 15-minute steps, then review the form and select Add window. Use the form for keyboard entry or windows spanning days. Enabled windows from all scopes appear below.</p>
      <p className="muted-note" aria-live="polite">{draftNotice}</p>
      <div className="scheduler-grid" aria-hidden="true">
        {DAYS.map((day, i) => <div className="scheduler-day" key={day}><div className="scheduler-day-name">{day.slice(0, 3)}</div><div className="scheduler-day-track" data-day={i} onPointerDown={(event) => startDrag(event, i)} onPointerMove={moveDrag} onPointerUp={finishDrag} onPointerCancel={cancelDrag} onLostPointerCapture={cancelDrag}>{rows.filter((r) => r.enabled).flatMap((r) => pieces(r, i).map((piece) => <div key={piece.key} title={`${scopeName(r.queue_id)}: ${describeWindow(r)}`} className="scheduler-block" style={{ top: `${piece.top}%`, height: `${piece.height}%` }} />))}<div className="scheduler-draft" /></div></div>)}
      </div>
      <h2 className="scheduler-heading">{t("scheduler.saved_windows")}</h2>
      {loading ? <p className="muted-note">{t("scheduler.loading")}</p> : !error && rows.length === 0 ? <p className="muted-note">{t("scheduler.empty")}</p> : null}
      <div className="scheduler-list">{rows.map((row) => <div className="scheduler-row" key={row.id}>
        <div className="scheduler-row-text"><strong>{scopeName(row.queue_id)}</strong><span>{describeWindow(row)}</span><span className="muted-note">{row.enabled ? "Enabled" : "Disabled"}</span></div>
        <Switch.Root className="switch-root" checked={row.enabled} disabled={busy} onCheckedChange={(v) => v ? void change("schedule_set_enabled", row, true) : confirmRelease(row, "disable")} aria-label={`Enable ${scopeName(row.queue_id)} ${describeWindow(row)}`}><Switch.Thumb className="switch-thumb" /></Switch.Root>
        <Button size="sm" variant="ghost" disabled={busy} onClick={() => confirmRelease(row, "delete")} aria-label={`Delete ${scopeName(row.queue_id)} ${describeWindow(row)}`}><TrashIcon width={16} height={16} /></Button>
      </div>)}</div>
      <BandwidthProfiles />
      <p className="muted-note scheduler-pending">{t("scheduler.when_done_note")}</p>
    </div>
  );
}
