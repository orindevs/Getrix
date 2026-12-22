import { invoke } from "@tauri-apps/api/core";
import { useState } from "react";
import { isTauriRuntime, errText } from "../lib/transport";
import { useStore } from "../lib/store";
import { Button } from "./Button";

/** Raw archive export is intentionally separate from the deferred site preview. */
export function ExperimentalOfflineExport() {
  const [source, setSource] = useState("");
  const [destination, setDestination] = useState("");
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");
  const [error, setError] = useState("");
  const safeMode = useStore((s) => s.safeMode);
  const desktop = isTauriRuntime();
  const run = async () => {
    if (busy || !desktop || safeMode || !source.trim() || !destination.trim()) return;
    setBusy(true); setMessage(""); setError("");
    try {
      const count = await invoke<number>("experimental_offline_export", { source: source.trim(), destination: destination.trim() });
      setMessage(`Exported ${count} text-only pages and an index.`);
    } catch (e) { setError(`${errText(e).replace(/\.$/, "")}. Partial files may remain.`); }
    finally { setBusy(false); }
  };
  return <section className="experimental-offline" aria-label="Experimental offline export">
    <p className="muted-note">Experimental and unverified. Export a raw capture to text-only pages with local links. Scripts, styling and media are not preserved. Use trusted absolute paths and an existing output directory; files are never overwritten.</p>
    {!desktop ? <p className="muted-note">Available only in the desktop app.</p> : null}
    {safeMode ? <p className="muted-note">Unavailable in safe mode.</p> : null}
    <div className="field"><label className="field-label" htmlFor="offline-source">Capture file</label><input id="offline-source" className="input" value={source} disabled={busy} onChange={(e) => setSource(e.target.value)} placeholder="Absolute path to raw capture" /></div>
    <div className="field"><label className="field-label" htmlFor="offline-destination">Existing output directory</label><input id="offline-destination" className="input" value={destination} disabled={busy} onChange={(e) => setDestination(e.target.value)} placeholder="Absolute path to trusted directory" /></div>
    <Button type="button" loading={busy} disabled={!desktop || safeMode || !source.trim() || !destination.trim()} onClick={() => void run()}>Export offline text</Button>
    {message ? <p role="status">{message}</p> : null}
    {error ? <p role="alert">{error}</p> : null}
  </section>;
}
