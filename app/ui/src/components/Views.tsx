import * as Select from "@radix-ui/react-select";
import * as Switch from "@radix-ui/react-switch";
import { useEffect, useRef, useState } from "react";
import { toast } from "sonner";
import { useStore } from "../lib/store";
import { errText, getTransport } from "../lib/transport";
import type { PatternType } from "../lib/types";
import { Button } from "./Button";
import { ChevronDownIcon, TrashIcon } from "./icons";
import { useTranslation } from "react-i18next";

function parseParallelLimit(value: string): number | null {
  const text = value.trim();
  if (!/^\d+$/.test(text)) return null;
  const n = Number(text);
  return Number.isSafeInteger(n) ? n : null;
}

function QueueParallelInput({ id, name, limit, refresh }: { id: string; name: string; limit: number; refresh: () => Promise<void> }) {
  const [value, setValue] = useState(String(limit));
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  useEffect(() => { setValue(String(limit)); setError(""); }, [limit]);
  const save = async () => {
    const next = parseParallelLimit(value);
    if (next === null) { setError("Enter a nonnegative whole number."); return; }
    setError("");
    if (next === limit) return;
    setBusy(true);
    try {
      await getTransport().command("queue_set_parallel", { id, parallel_limit: next });
      await refresh();
    } catch (e) { setError(errText(e)); }
    finally { setBusy(false); }
  };
  return (
    <div className="field">
      <input className="input mono" style={{ width: 76, textAlign: "right" }} value={value} disabled={busy}
        aria-label={`Max parallel for ${name}`} aria-invalid={!!error} inputMode="numeric"
        onChange={(e) => { setValue(e.target.value); setError(""); }} onBlur={() => void save()}
        onKeyDown={(e) => { if (e.key === "Enter") e.currentTarget.blur(); }} />
      {error ? <span className="field-hint is-error" role="alert">{error}</span> : null}
    </div>
  );
}

function QueueSpeedInput({ id, name, rate, refresh }: { id: string; name: string; rate: number; refresh: () => Promise<void> }) {
  const [value, setValue] = useState(String(rate));
  const [busy, setBusy] = useState(false);
  useEffect(() => setValue(String(rate)), [rate]);
  const save = async () => {
    const n = Number(value);
    if (!/^\d+$/.test(value) || !Number.isSafeInteger(n) || n < 0 || n > 1000000000000) {
      setValue(String(rate));
      toast.error("Enter a whole number from 0 to 1000000000000");
      return;
    }
    if (n === rate) return;
    setBusy(true);
    try {
      await getTransport().command("queue_set_speed_limit", { id, speed_limit_bps: n });
      await refresh();
    } catch (e) { setValue(String(rate)); toast.error(errText(e)); }
    finally { setBusy(false); }
  };
  return <input className="input mono" style={{ width: 120, textAlign: "right" }} value={value} disabled={busy} aria-label={`Direct download limit in bytes per second for ${name}`} inputMode="numeric" onChange={(e) => setValue(e.target.value)} onBlur={() => void save()} onKeyDown={(e) => { if (e.key === "Enter") e.currentTarget.blur(); }} />;
}

export function QueuesView() {
  const { t } = useTranslation();
  const queues = useStore((s) => s.queues);
  const downloads = useStore((s) => s.downloads);
  const total = useStore((s) => s.total);
  const refreshLists = useStore((s) => s.refreshLists);
  const askConfirm = useStore((s) => s.askConfirm);
  const [name, setName] = useState("");
  const [limit, setLimit] = useState("0");
  const [createError, setCreateError] = useState("");
  const [creating, setCreating] = useState(false);
  const creatingRef = useRef(false);

  const create = async () => {
    const trimmed = name.trim();
    if (!trimmed || creatingRef.current) return;
    const parallel = parseParallelLimit(limit);
    if (parallel === null) { setCreateError("Enter a nonnegative whole number for max parallel."); return; }
    creatingRef.current = true;
    setCreating(true);
    setCreateError("");
    try {
      await getTransport().command("queue_create", { name: trimmed, parallel_limit: parallel });
      setName("");
      setLimit("0");
      await refreshLists();
      toast.success("Queue created");
    } catch (e) { setCreateError(`${errText(e).replace(/\.$/, "")}. Check the queue list before retrying if the outcome is unknown.`); }
    finally { creatingRef.current = false; setCreating(false); }
  };

  const remove = async (id: string) => {
    try {
      await getTransport().command("queue_delete", { id });
      await refreshLists();
    } catch (e) { toast.error(errText(e)); }
  };

  return (
    <div className="list-view">
      <h1 className="set-title">{t("views.queues_title")}</h1>
      <p className="set-sub">Set concurrency and shared direct-download limits per queue. 0 means no queue-specific cap; the global limits still apply. Pause active downloads before moving or deleting their queue.</p>
      <div className="create-bar">
        <div className="field">
          <label className="field-label" htmlFor="q-name">{t("views.queue_name")}</label>
          <input id="q-name" className="input" value={name} disabled={creating} placeholder={t("views.night_queue")} onChange={(e) => setName(e.target.value)} onKeyDown={(e) => { if (e.key === "Enter") void create(); }} />
        </div>
        <div className="field" style={{ flex: "0 0 140px" }}>
          <label className="field-label" htmlFor="q-limit">{t("views.max_parallel_global")}</label>
          <input id="q-limit" className="input mono" value={limit} disabled={creating} inputMode="numeric" aria-invalid={!!createError && parseParallelLimit(limit) === null} onChange={(e) => { setLimit(e.target.value); setCreateError(""); }} />
        </div>
        <Button variant="primary" disabled={!name.trim() || creating} loading={creating} onClick={() => void create()}>{t("views.create_queue")}</Button>
      </div>
      {createError ? <p className="field-hint is-error" role="alert">{createError}</p> : null}
      {queues.length === 0 && !createError ? (
        <div className="empty-state" style={{ paddingTop: 24 }}>
          <div className="es-title">No queues yet</div>
          <p className="es-text">Create one above to give a group of downloads its own concurrency and speed limits.</p>
        </div>
      ) : null}
      {queues.map((q, index) => {
        const count = downloads.filter((d) => d.queue_id === q.id).length;
        const isDefault = index === 0;
        return (
          <div className="queue-row" key={q.id}>
            <span style={{ fontWeight: 500, minWidth: 160 }}>{q.name}</span>
            <span className="mono" style={{ color: "var(--color-muted)" }}>{count} {total > downloads.length ? "loaded " : ""}download{count === 1 ? "" : "s"}</span>
            <span style={{ flex: 1 }} />
            <span className="muted-note">{t("views.max_parallel")}</span>
            <QueueParallelInput id={q.id} name={q.name} limit={q.parallel_limit} refresh={refreshLists} />
            <span className="muted-note">{t("views.bytes_s")}</span>
            <QueueSpeedInput id={q.id} name={q.name} rate={q.speed_limit_bps} refresh={refreshLists} />
            <Button size="sm" variant="ghost" disabled={isDefault} title={isDefault ? "The default queue cannot be deleted" : "Delete queue"} onClick={() => askConfirm({
              title: "Delete queue?",
              body: "Assigned downloads move to the default queue. Queue-specific schedule and bandwidth windows are deleted, and queue references in rules and sites are cleared. Active downloads and managed torrents can prevent deletion. This cannot be undone.",
              confirmLabel: "Delete queue", danger: true, onConfirm: () => void remove(q.id),
            })} aria-label={`Delete ${q.name}`}>
              <TrashIcon width={16} height={16} />
            </Button>
          </div>
        );
      })}
    </div>
  );
}

const PATTERN_TYPES: { value: PatternType; label: string; hint: string }[] = [
  { value: "host_suffix", label: "Host suffix", hint: "github.com" },
  { value: "host_contains", label: "Host contains", hint: "cdn-" },
  { value: "url_contains", label: "URL contains", hint: "/releases/" },
  { value: "extension", label: "Extension", hint: "iso" },
];

export function RulesView() {
  const { t } = useTranslation();
  const rules = useStore((s) => s.rules);
  const categories = useStore((s) => s.categories);
  const listsStatus = useStore((s) => s.listsStatus);
  const refreshLists = useStore((s) => s.refreshLists);
  const askConfirm = useStore((s) => s.askConfirm);
  const [name, setName] = useState("");
  const [type, setType] = useState<PatternType>("extension");
  const [pattern, setPattern] = useState("");
  const [categoryId, setCategoryId] = useState("__none__");
  const [enabled, setEnabled] = useState(true);

  const create = async () => {
    if (!name.trim() || !pattern.trim()) return;
    try {
      await getTransport().command("rule_create", {
        name: name.trim(),
        pattern_type: type,
        pattern: pattern.trim(),
        category_id: categoryId === "__none__" ? undefined : categoryId,
        enabled,
      });
      setName("");
      setPattern("");
      await refreshLists();
      toast.success("Rule created");
    } catch (e) { toast.error(errText(e)); }
  };

  const toggle = async (id: string, value: boolean) => {
    try {
      await getTransport().command("rule_set_enabled", { id, enabled: value });
      await refreshLists();
    } catch (e) { toast.error(errText(e)); }
  };

  const remove = async (id: string) => {
    try {
      await getTransport().command("rule_delete", { id });
      await refreshLists();
    } catch (e) { toast.error(errText(e)); }
  };

  const catName = (id: string | null) => (id ? (categories.find((c) => c.id === id)?.name ?? "—") : "None");

  return (
    <div className="list-view">
      <h1 className="set-title">{t("views.rules_title")}</h1>
      <p className="set-sub">Rules route matching downloads to a category or queue. Site rules win, then rules, then defaults.</p>
      <div className="create-bar">
        <div className="field">
          <label className="field-label" htmlFor="r-name">{t("views.rule_name")}</label>
          <input id="r-name" className="input" value={name} placeholder="ISOs to ISO folder" onChange={(e) => setName(e.target.value)} />
        </div>
        <div className="field" style={{ flex: "0 0 170px" }}>
          <span className="field-label">{t("views.match")}</span>
          <Select.Root value={type} onValueChange={(v) => setType(v as PatternType)}>
            <Select.Trigger className="select-trigger" aria-label={t("views.match_type")}>
              <Select.Value />
              <ChevronDownIcon />
            </Select.Trigger>
            <Select.Portal>
              <Select.Content className="select-content" position="popper" sideOffset={4}>
                <Select.Viewport>
                  {PATTERN_TYPES.map((p) => (
                    <Select.Item key={p.value} value={p.value} className="select-item"><Select.ItemText>{p.label}</Select.ItemText></Select.Item>
                  ))}
                </Select.Viewport>
              </Select.Content>
            </Select.Portal>
          </Select.Root>
        </div>
        <div className="field">
          <label className="field-label" htmlFor="r-pattern">{t("views.pattern")}</label>
          <input id="r-pattern" className="input mono" value={pattern} placeholder={PATTERN_TYPES.find((p) => p.value === type)?.hint} onChange={(e) => setPattern(e.target.value)} onKeyDown={(e) => { if (e.key === "Enter") void create(); }} />
        </div>
        <div className="field" style={{ flex: "0 0 170px" }}>
          <span className="field-label">{t("views.category")}</span>
          <Select.Root value={categoryId} onValueChange={setCategoryId}>
            <Select.Trigger className="select-trigger" aria-label={t("views.category")}>
              <Select.Value />
              <ChevronDownIcon />
            </Select.Trigger>
            <Select.Portal>
              <Select.Content className="select-content" position="popper" sideOffset={4}>
                <Select.Viewport>
                  <Select.Item value="__none__" className="select-item"><Select.ItemText>{t("common.none")}</Select.ItemText></Select.Item>
                  {categories.map((c) => (
                    <Select.Item key={c.id} value={c.id} className="select-item"><Select.ItemText>{c.name}</Select.ItemText></Select.Item>
                  ))}
                </Select.Viewport>
              </Select.Content>
            </Select.Portal>
          </Select.Root>
        </div>
        <Button variant="primary" disabled={!name.trim() || !pattern.trim()} onClick={() => void create()}>{t("views.create_rule")}</Button>
      </div>
      {rules.length === 0 ? (
        <div className="panel-empty"><span>{listsStatus === "loading" ? "Loading rules…" : listsStatus === "unavailable" ? "Rules are unavailable. Retry using the banner above." : "No rules yet. Create one above to route downloads automatically."}</span></div>
      ) : (
        rules.map((r) => (
          <div className="rule-row" key={r.id}>
            <span className="r-name">{r.name}</span>
            <span className="r-pattern">{r.pattern}</span>
            <span className="r-type">{r.pattern_type}</span>
            <span className="muted-note">{catName(r.category_id)}</span>
            <Switch.Root className="switch-root" checked={r.enabled} onCheckedChange={(v) => void toggle(r.id, v)} aria-label={`Enable ${r.name}`}>
              <Switch.Thumb className="switch-thumb" />
            </Switch.Root>
            <Button size="sm" variant="ghost" onClick={() => askConfirm({
              title: "Delete rule?",
              body: "This rule will no longer route future downloads. Existing downloads are not removed. This cannot be undone.",
              confirmLabel: "Delete rule", danger: true, onConfirm: () => void remove(r.id),
            })} aria-label={`Delete ${r.name}`}>
              <TrashIcon width={16} height={16} />
            </Button>
          </div>
        ))
      )}
    </div>
  );
}


