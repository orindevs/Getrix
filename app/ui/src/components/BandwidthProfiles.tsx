import * as Switch from "@radix-ui/react-switch";
import { useCallback, useEffect, useState } from "react";
import { toast } from "sonner";
import { useStore } from "../lib/store";
import { errText, getTransport } from "../lib/transport";
import type { BandwidthProfile, BandwidthWindow } from "../lib/types";
import { Button } from "./Button";
import { TrashIcon } from "./icons";

const DAYS = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];
const GLOBAL = "__global__";
const WEEK = 10080;
function minute(time: string): number | null {
  const parts = /^(\d{2}):(\d{2})$/.exec(time);
  if (!parts) return null;
  const hours = Number(parts[1]), minutes = Number(parts[2]);
  return hours < 24 && minutes < 60 ? hours * 60 + minutes : null;
}
function labelMinute(value: number): string {
  return `${DAYS[Math.floor(value / 1440)]} ${String(Math.floor(value % 1440 / 60)).padStart(2, "0")}:${String(value % 60).padStart(2, "0")}`;
}
function labelWindow(row: BandwidthWindow): string {
  return `${labelMinute(row.window.start)} to ${labelMinute((row.window.start + row.window.duration) % WEEK)}${row.window.duration === WEEK ? " (full week)" : ""}`;
}

export function BandwidthProfiles() {
  const queues = useStore((s) => s.queues);
  const askConfirm = useStore((s) => s.askConfirm);
  const [profiles, setProfiles] = useState<BandwidthProfile[]>([]);
  const [windows, setWindows] = useState<BandwidthWindow[]>([]);
  const [loading, setLoading] = useState(true);
  const [loadFailed, setLoadFailed] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [name, setName] = useState("");
  const [rate, setRate] = useState("0");
  const [selected, setSelected] = useState("");
  const [scope, setScope] = useState(GLOBAL);
  const [startDay, setStartDay] = useState("0");
  const [endDay, setEndDay] = useState("1");
  const [startTime, setStartTime] = useState("22:00");
  const [endTime, setEndTime] = useState("06:00");

  const refresh = useCallback(async () => {
    try {
      const t = getTransport();
      const [p, w] = await Promise.all([
        t.command<{ items: BandwidthProfile[] }>("bandwidth_profile_list"),
        t.command<{ items: BandwidthWindow[] }>("bandwidth_window_list"),
      ]);
      setProfiles(p.items); setWindows(w.items); setLoadFailed(false); setError("");
      setSelected((old) => p.items.some((x) => x.id === old) ? old : p.items[0]?.id ?? "");
    } catch (e) { setLoadFailed(true); setError(errText(e)); }
    finally { setLoading(false); }
  }, []);
  useEffect(() => { void refresh(); }, [refresh]);

  const createProfile = async () => {
    const n = Number(rate);
    if (!name.trim() || !/^\d+$/.test(rate) || !Number.isSafeInteger(n) || n < 0 || n > 1000000000000) { setError("Enter a name and a whole-number rate from 0 to 1000000000000."); return; }
    setBusy(true);
    try {
      const row = await getTransport().command<BandwidthProfile>("bandwidth_profile_create", { name: name.trim(), speed_limit_bps: n });
      await refresh(); setSelected(row.id); setName(""); setRate("0"); toast.success("Profile created");
    } catch (e) { setError(errText(e)); }
    finally { setBusy(false); }
  };
  const createWindow = async () => {
    const a = minute(startTime), b = minute(endTime);
    if (a === null || b === null || !selected) { setError("Choose a profile and valid times."); return; }
    const start = Number(startDay) * 1440 + a, end = Number(endDay) * 1440 + b;
    const duration = (end - start + WEEK) % WEEK;
    if (!duration) { setError("Start and end must differ."); return; }
    setBusy(true);
    try {
      await getTransport().command("bandwidth_window_create", { profile_id: selected, queue_id: scope === GLOBAL ? null : scope, start, duration, enabled: true });
      await refresh(); toast.success("Bandwidth window added");
    } catch (e) { setError(errText(e)); }
    finally { setBusy(false); }
  };
  const change = async (cmd: string, payload: Record<string, unknown>) => {
    setBusy(true);
    try { await getTransport().command(cmd, payload); await refresh(); }
    catch (e) { setError(errText(e)); }
    finally { setBusy(false); }
  };
  const confirmWindow = (row: BandwidthWindow, action: "disable" | "delete") => {
    const run = () => { void change(action === "delete" ? "bandwidth_window_delete" : "bandwidth_window_set_enabled", action === "delete" ? { id: row.id } : { id: row.id, enabled: false }); };
    if (!row.enabled) { run(); return; }
    askConfirm({ title: action === "delete" ? "Delete bandwidth window?" : "Disable bandwidth window?", body: "If this window is active, the manual limit for its scope will apply immediately. Download speeds may increase or decrease.", confirmLabel: action === "delete" ? "Delete bandwidth window" : "Disable bandwidth window", danger: action === "delete", onConfirm: run });
  };
  const scopeName = (id: string | null) => id === null ? "All queues" : queues.find((q) => q.id === id)?.name ?? "Unknown queue";
  return (
    <section aria-labelledby="bandwidth-title">
      <h2 id="bandwidth-title" className="scheduler-heading">Bandwidth profiles</h2>
      <p className="muted-note">Create named rates for direct downloads, then schedule them globally or for a queue. An active profile replaces that scope’s manual limit; outside the window the manual limit returns. A rate of 0 means unlimited for that scope. Global and queue limits both apply.</p>
      <div className="create-bar scheduler-form">
        <div className="field"><label className="field-label" htmlFor="profile-name">Profile name</label><input id="profile-name" className="input" maxLength={100} value={name} onChange={(e) => setName(e.target.value)} placeholder="Light" /></div>
        <div className="field"><label className="field-label" htmlFor="profile-rate">Rate in bytes per second</label><input id="profile-rate" className="input mono" inputMode="numeric" value={rate} onChange={(e) => setRate(e.target.value)} /></div>
        <Button disabled={busy || loading || loadFailed} onClick={() => void createProfile()}>Create profile</Button>
      </div>
      {profiles.length === 0 && !loading && !loadFailed ? <p className="muted-note">No profiles yet.</p> : null}
      <div>{profiles.map((p) => <div className="scheduler-row" key={p.id}><div className="scheduler-row-text"><strong>{p.name}</strong><span>{p.speed_limit_bps === 0 ? "Unlimited" : `${p.speed_limit_bps} bytes/s`}</span></div><Button size="sm" variant="ghost" disabled={busy} onClick={() => void change("bandwidth_profile_delete", { id: p.id })} aria-label={`Delete profile ${p.name}`}><TrashIcon width={13} height={13} /></Button></div>)}</div>
      <h3 className="scheduler-heading">Schedule a profile</h3>
      <p className="muted-note">New windows are enabled immediately. An end earlier in the week wraps to the next week. Same-scope bandwidth windows cannot overlap.</p>
      <div className="create-bar scheduler-form">
        <div className="field"><label className="field-label" htmlFor="profile-select">Profile</label><select id="profile-select" className="input" value={selected} onChange={(e) => setSelected(e.target.value)}><option value="" disabled>Choose a profile</option>{profiles.map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}</select></div>
        <div className="field"><label className="field-label" htmlFor="profile-scope">Bandwidth scope</label><select id="profile-scope" className="input" value={scope} onChange={(e) => setScope(e.target.value)}><option value={GLOBAL}>All queues</option>{queues.map((q) => <option key={q.id} value={q.id}>{q.name}</option>)}</select></div>
        <div className="field"><label className="field-label" htmlFor="profile-start-day">Bandwidth start day</label><select id="profile-start-day" className="input" value={startDay} onChange={(e) => setStartDay(e.target.value)}>{DAYS.map((d, i) => <option key={d} value={i}>{d}</option>)}</select></div>
        <div className="field"><label className="field-label" htmlFor="profile-start-time">Bandwidth start time</label><input id="profile-start-time" className="input mono" type="time" value={startTime} onChange={(e) => setStartTime(e.target.value)} /></div>
        <div className="field"><label className="field-label" htmlFor="profile-end-day">Bandwidth end day</label><select id="profile-end-day" className="input" value={endDay} onChange={(e) => setEndDay(e.target.value)}>{DAYS.map((d, i) => <option key={d} value={i}>{d}</option>)}</select></div>
        <div className="field"><label className="field-label" htmlFor="profile-end-time">Bandwidth end time</label><input id="profile-end-time" className="input mono" type="time" value={endTime} onChange={(e) => setEndTime(e.target.value)} /></div>
        <Button disabled={busy || loading || loadFailed || !selected} onClick={() => void createWindow()}>Add bandwidth window</Button>
      </div>
      {error ? <div className="inline-result is-error scheduler-error" role="alert">{error} <Button size="sm" variant="ghost" onClick={() => void refresh()}>Retry</Button></div> : null}
      {loading ? <p className="muted-note">Loading bandwidth profiles…</p> : windows.length === 0 && !loadFailed ? <p className="muted-note">No bandwidth windows yet.</p> : null}
      {windows.map((w) => <div className="scheduler-row" key={w.id}>
        <div className="scheduler-row-text"><strong>{w.profile_name}</strong><span>{scopeName(w.queue_id)}</span><span>{labelWindow(w)}</span><span className="muted-note">{w.enabled ? "Enabled" : "Disabled"}</span></div>
        <Switch.Root className="switch-root" checked={w.enabled} disabled={busy} onCheckedChange={(v) => v ? void change("bandwidth_window_set_enabled", { id:w.id, enabled:true }) : confirmWindow(w, "disable")} aria-label={`Enable bandwidth ${w.profile_name} ${scopeName(w.queue_id)} ${labelWindow(w)}`}><Switch.Thumb className="switch-thumb" /></Switch.Root>
        <Button size="sm" variant="ghost" disabled={busy} onClick={() => confirmWindow(w, "delete")} aria-label={`Delete bandwidth ${w.profile_name} ${scopeName(w.queue_id)} ${labelWindow(w)}`}><TrashIcon width={13} height={13} /></Button>
      </div>)}
    </section>
  );
}
