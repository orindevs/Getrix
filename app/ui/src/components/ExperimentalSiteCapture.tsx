import { invoke } from "@tauri-apps/api/core";
import { useState } from "react";
import { errText, isTauriRuntime } from "../lib/transport";
import { useStore } from "../lib/store";
import { Button } from "./Button";

export function ExperimentalSiteCapture() {
  const [url, setUrl] = useState("");
  const [destination, setDestination] = useState("");
  const [consent, setConsent] = useState(false);
  const [busy, setBusy] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [message, setMessage] = useState("");
  const [error, setError] = useState("");
  const safeMode = useStore((s) => s.safeMode);
  const desktop = isTauriRuntime();
  const run = async () => {
    if (busy || !desktop || safeMode || !consent || !url.trim() || !destination.trim()) return;
    setBusy(true); setMessage(""); setError("");
    try {
      const count = await invoke<number>("experimental_site_capture", { url: url.trim(), destination: destination.trim(), confirmNetwork: true });
      setMessage(`Captured ${count} responses in a raw archive.`);
    } catch (e) { setError(`${errText(e).replace(/\.$/, "")}. An empty or partial file may remain.`); }
    finally { setBusy(false); setCancelling(false); setConsent(false); }
  };
  const cancel = async () => {
    if (!busy || cancelling) return;
    setCancelling(true);
    try { await invoke("experimental_site_capture_cancel"); }
    catch (e) { setError(errText(e)); setCancelling(false); }
  };
  return <section aria-label="Experimental site capture">
    <p className="muted-note">Experimental and unverified. Contacts the site and stores untrusted raw responses and URLs, including queries. Up to 20 pages, depth 2, 1 MiB total. A robots.txt response is required. Use a trusted absolute output path; existing files are never overwritten. Failed jobs may leave partial files. This is not a download-manager job. Cancellation is best-effort and may wait for a network timeout; cancelled jobs may leave partial files.</p>
    {!desktop ? <p className="muted-note">Available only in the desktop app.</p> : null}
    {safeMode ? <p className="muted-note">Unavailable in safe mode.</p> : null}
    <div className="field"><label className="field-label" htmlFor="capture-url">Site URL</label><input id="capture-url" className="input" value={url} disabled={busy} onChange={(e) => { setUrl(e.target.value); setConsent(false); }} placeholder="https://example.com/" /></div>
    <div className="field"><label className="field-label" htmlFor="capture-destination">New capture file</label><input id="capture-destination" className="input" value={destination} disabled={busy} onChange={(e) => { setDestination(e.target.value); setConsent(false); }} placeholder="Absolute path to new file" /></div>
    <label><input type="checkbox" checked={consent} disabled={busy} onChange={(e) => setConsent(e.target.checked)} /> I agree to contact this site and save its responses.</label>
    <div><Button type="button" loading={busy} disabled={!desktop || safeMode || !consent || !url.trim() || !destination.trim()} onClick={() => void run()}>Capture site</Button>{busy ? <Button type="button" disabled={cancelling} onClick={() => void cancel()}>{cancelling ? "Cancelling…" : "Cancel site capture"}</Button> : null}</div>
    {message ? <p role="status">{message}</p> : null}
    {error ? <p role="alert">{error}</p> : null}
  </section>;
}
