import { invoke } from "@tauri-apps/api/core";
import { useState } from "react";
import { errText, isTauriRuntime } from "../lib/transport";
import { useStore } from "../lib/store";
import { Button } from "./Button";

export function ExperimentalFtp() {
  const [url, setUrl] = useState("");
  const [ip, setIp] = useState("");
  const [destination, setDestination] = useState("");
  const [limit, setLimit] = useState("1048576");
  const [consent, setConsent] = useState(false);
  const [resume, setResume] = useState(false);
  const [partialConsent, setPartialConsent] = useState(false);
  const [busy, setBusy] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [message, setMessage] = useState("");
  const [error, setError] = useState("");
  const safeMode = useStore((s) => s.safeMode);
  const desktop = isTauriRuntime();
  const validLimit = /^\d+$/.test(limit) && Number.isSafeInteger(Number(limit)) && Number(limit) >= 1 && Number(limit) <= 17179869184;
  const run = async () => {
    if (busy || !desktop || safeMode || !consent || (resume && !partialConsent) || !url.trim() || !ip.trim() || !destination.trim() || !validLimit) return;
    setBusy(true); setMessage(""); setError("");
    try {
      const count = await invoke<number>("experimental_ftp_get", { url: url.trim(), serverIp: ip.trim(), destination: destination.trim(), maxBytes: Number(limit), confirmPlaintext: true, resumeExisting: resume, confirmPartial: partialConsent });
      setMessage(resume ? `Verified and retrieved ${count} total bytes into the selected partial.` : `Retrieved ${count} bytes.`);
    } catch (e) { setError(`${errText(e).replace(/\.$/, "")}. An empty or partial file may remain.`); }
    finally { setBusy(false); setCancelling(false); setConsent(false); setPartialConsent(false); }
  };
  const cancel = async () => {
    if (!busy || cancelling) return;
    setCancelling(true);
    try { await invoke("experimental_ftp_cancel"); }
    catch (e) { setError(errText(e)); setCancelling(false); }
  };
  return <section aria-label="Experimental FTP retrieval">
    <p className="muted-note">Experimental and unverified. Anonymous FTP is plaintext: data can be observed or changed. Supply an independently verified server IP for the URL host and a trusted absolute new file path. Not a queue job. Cancellation is best-effort and may wait for a network timeout; failed or cancelled jobs may leave partial files.</p>
    {!desktop ? <p className="muted-note">Available only in the desktop app.</p> : null}
    {safeMode ? <p className="muted-note">Unavailable in safe mode.</p> : null}
    <div className="field"><label className="field-label" htmlFor="ftp-url">FTP URL</label><input id="ftp-url" className="input" value={url} disabled={busy} onChange={(e) => { setUrl(e.target.value); setConsent(false); setPartialConsent(false); }} placeholder="ftp://example.com/file" /></div>
    <div className="field"><label className="field-label" htmlFor="ftp-ip">Verified server IP</label><input id="ftp-ip" className="input" value={ip} disabled={busy} onChange={(e) => { setIp(e.target.value); setConsent(false); setPartialConsent(false); }} placeholder="IPv4 or IPv6 address" /></div>
    <label><input type="checkbox" checked={resume} disabled={busy} onChange={(e) => { setResume(e.target.checked); setConsent(false); setPartialConsent(false); }} /> Resume an existing partial (Unix only)</label>
    <div className="field"><label className="field-label" htmlFor="ftp-destination">{resume ? "Existing partial file" : "New output file"}</label><input id="ftp-destination" className="input" value={destination} disabled={busy} onChange={(e) => { setDestination(e.target.value); setConsent(false); setPartialConsent(false); }} placeholder={resume ? "Absolute path to existing partial" : "Absolute path to new file"} /></div>
    {resume ? <><p className="muted-note">Use a trusted directory and an exclusively owned regular file. The full prefix is retransferred and verified, not authenticated; failures may leave appended bytes. Windows is unsupported.</p><label><input type="checkbox" checked={partialConsent} disabled={busy} onChange={(e) => setPartialConsent(e.target.checked)} /> I own this partial exclusively and allow appending to it.</label></> : null}
    <div className="field"><label className="field-label" htmlFor="ftp-limit">Maximum bytes</label><input id="ftp-limit" className="input" inputMode="numeric" value={limit} disabled={busy} onChange={(e) => { setLimit(e.target.value); setConsent(false); setPartialConsent(false); }} /></div>
    <label><input type="checkbox" checked={consent} disabled={busy} onChange={(e) => setConsent(e.target.checked)} /> I accept plaintext FTP and have verified the server IP.</label>
    <div><Button type="button" loading={busy} disabled={!desktop || safeMode || !consent || (resume && !partialConsent) || !url.trim() || !ip.trim() || !destination.trim() || !validLimit} onClick={() => void run()}>Retrieve FTP file</Button>{busy ? <Button type="button" disabled={cancelling} onClick={() => void cancel()}>{cancelling ? "Cancelling…" : "Cancel FTP retrieval"}</Button> : null}</div>
    {message ? <p role="status">{message}</p> : null}
    {error ? <p role="alert">{error}</p> : null}
  </section>;
}
