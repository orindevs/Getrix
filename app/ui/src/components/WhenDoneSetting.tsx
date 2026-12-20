import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { errText, getTransport, isTauriRuntime } from "../lib/transport";
import { Button } from "./Button";

export type WhenDoneAction = "none" | "quit_app" | "sleep" | "hibernate" | "shutdown" | "run_command";
export interface WhenDoneValue { action: WhenDoneAction; program?: string; args?: string[] }
export interface WhenDoneSettingsBridge {
  load(): Promise<{ value: WhenDoneValue; platform: string }>;
  save(value: WhenDoneValue): Promise<void>;
}
const desktopBridge: WhenDoneSettingsBridge = {
  load: async () => {
    const [value, info] = await Promise.all([invoke<WhenDoneValue>("get_when_done"), getTransport().appInfo()]);
    return { value, platform: info.platform };
  },
  save: (value) => invoke("set_when_done", { value }),
};
const labels: Record<WhenDoneAction, string> = {
  none: "Do nothing", quit_app: "Quit Getrix", sleep: "Sleep computer", hibernate: "Hibernate computer",
  shutdown: "Shut down computer", run_command: "Run configured command",
};

/** The setting is desktop-only; selecting an option does not save it. */
export function WhenDoneSetting({ bridge = isTauriRuntime() ? desktopBridge : null }: { bridge?: WhenDoneSettingsBridge | null }) {
  const [current, setCurrent] = useState<WhenDoneAction | null>(null);
  const [draft, setDraft] = useState<WhenDoneAction>("none");
  const [platform, setPlatform] = useState("");
  const [program, setProgram] = useState("");
  const [args, setArgs] = useState("");
  const [savedArgs, setSavedArgs] = useState<string[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(true);
  const [reload, setReload] = useState(0);
  const saving = useRef(false);
  useEffect(() => {
    if (!bridge) { setBusy(false); return; }
    let disposed = false;
    setBusy(true); setError(null);
    void bridge.load().then(({ value, platform: os }) => {
      if (disposed) return;
      if (!Object.hasOwn(labels, value.action)) throw new Error("Unknown when-done action");
      setCurrent(value.action); setDraft(value.action); setPlatform(os);
      const loadedArgs = value.args ?? [];
      setProgram(value.program ?? ""); setSavedArgs(loadedArgs); setArgs(loadedArgs.join("\n"));
    }).catch((e) => { if (!disposed) setError(`Could not load the setting: ${errText(e)}`); })
      .finally(() => { if (!disposed) setBusy(false); });
    return () => { disposed = true; };
  }, [bridge, reload]);
  async function save() {
    if (!bridge || saving.current || current === null || (draft === "run_command" && !program.trim())) return;
    saving.current = true;
    setBusy(true); setError(null);
    const nextArgs = args === savedArgs.join("\n") ? savedArgs : args ? args.split("\n") : [];
    try {
      await bridge.save(draft === "run_command" ? { action: draft, program, args: nextArgs } : { action: draft });
      setCurrent(draft);
      setSavedArgs(draft === "run_command" ? nextArgs : []);
    }
    catch (e) { setCurrent(null); setError(`Save could not be confirmed; reload the setting before making another change: ${errText(e)}`); }
    finally { saving.current = false; setBusy(false); }
  }
  if (!bridge) return <p className="set-desc">Available in the desktop application only.</p>;
  const powerSupported = platform === "linux" || platform === "windows";
  const powerDraft = draft === "sleep" || draft === "hibernate" || draft === "shutdown";
  return (
    <div>
      <label htmlFor="when-done-setting" className="visually-hidden">When all downloads finish</label>
      <div className="when-done-controls">
      <select id="when-done-setting" className="input" value={draft} disabled={busy || current === null} onChange={(e) => setDraft(e.target.value as WhenDoneAction)}>
        <option value="none">{labels.none}</option>
        <option value="quit_app">{labels.quit_app}</option>
        <option value="sleep" disabled={!powerSupported}>{labels.sleep}</option>
        <option value="hibernate" disabled={!powerSupported}>{labels.hibernate}</option>
        <option value="shutdown" disabled={!powerSupported}>{labels.shutdown}</option>
        <option value="run_command">{labels.run_command}</option>
      </select>
      <Button onClick={() => void save()} disabled={busy || current === null || (draft === current && draft !== "run_command") || (draft === "run_command" && !program.trim()) || (powerDraft && !powerSupported)}>Apply</Button>
      </div>
      {current !== null ? <p className="set-desc">Currently saved: {labels[current]}. This remains in effect until changed.</p> : null}
      {busy ? <p className="set-desc" role="status">{current === null ? "Loading…" : "Saving…"}</p> : null}
      {draft !== "none" ? <p className="set-desc">If applied, this action can start when Getrix detects that monitored work has stopped, including after work is paused, cancelled, or fails. It is not limited to successful downloads. A 30-second countdown allows cancellation.</p> : null}
      {powerDraft ? <p className="set-desc">Unsaved work in other apps may be affected. Operating-system support is not guaranteed; Windows power actions are not yet verified on a real device.</p> : null}
      {draft === "run_command" ? <div>
        <p className="set-desc">Off unless explicitly selected. Enter an absolute executable path and fixed arguments, one per line. Download details are never inserted. The executable path is saved exactly as entered. Each edited line becomes an argument; leave the field empty for no arguments. Existing arguments stay unchanged if this field is not edited.</p>
        {savedArgs.some((arg) => arg.includes("\n")) || (savedArgs.length === 1 && savedArgs[0] === "") ? <p className="set-desc">The saved arguments contain a boundary that cannot be represented unambiguously here. Editing the arguments replaces them using one argument per line.</p> : null}
        <label className="field-label" htmlFor="when-done-program">Executable path</label>
        <input id="when-done-program" className="input" value={program} disabled={busy} onChange={(e) => setProgram(e.target.value)} />
        <label className="field-label" htmlFor="when-done-args">Fixed arguments, one per line</label>
        <textarea id="when-done-args" className="input" value={args} disabled={busy} onChange={(e) => setArgs(e.target.value)} />
      </div> : null}
      {error ? <p role="alert">{error} {current === null ? <Button onClick={() => setReload((n) => n + 1)}>Retry</Button> : null}</p> : null}
    </div>
  );
}
