// Prototype client only. No server or public route wires this component in.
// Do not use until the HTTPS listener, authorization and delivery are verified.
import { useEffect, useRef, useState } from "react";
import { parseRemoteSummary, RemoteSummary, type RemoteSummaryData } from "./RemoteSummary";

export async function fetchRemoteSummary(token: string, request: typeof fetch = fetch, signal?: AbortSignal): Promise<RemoteSummaryData> {
  if (!/^[a-f0-9]{64}$/.test(token)) throw new Error("Enter the 64-character access token.");
  // Same-origin path only. Never put the credential in a URL or cookie.
  const response = await request("/api/summary", { method: "POST", headers: { Authorization: `Bearer ${token}` }, body: "", credentials: "omit", cache: "no-store", redirect: "error", mode: "same-origin", signal });
  if (!response.ok || !response.body) throw new Error("Summary request failed or access was denied.");
  const reader = response.body.getReader();
  const chunks: Uint8Array[] = [];
  let length = 0;
  try {
    for (;;) {
      const part = await reader.read();
      if (part.done) break;
      length += part.value.byteLength;
      if (length > 8192) throw new Error("Summary response is too large.");
      chunks.push(part.value);
    }
  } catch (error) { await reader.cancel().catch(() => undefined); throw error; }
  const bytes = new Uint8Array(length);
  let offset = 0;
  for (const chunk of chunks) { bytes.set(chunk, offset); offset += chunk.length; }
  let parsed: RemoteSummaryData | null = null;
  try { parsed = parseRemoteSummary(JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(bytes))); }
  catch { throw new Error("Invalid summary response."); }
  if (!parsed) throw new Error("Invalid summary response.");
  return parsed;
}

export function RemoteDashboard() {
  const [token, setToken] = useState("");
  const [data, setData] = useState<RemoteSummaryData | null>(null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const active = useRef<AbortController | null>(null);
  useEffect(() => () => { active.current?.abort(); active.current = null; }, []);
  const clear = () => { active.current?.abort(); active.current = null; setBusy(false); setToken(""); setData(null); setError(""); };
  const secure = typeof window !== "undefined" && window.location.protocol === "https:";
  const refresh = async () => {
    if (busy || !secure) return;
    setBusy(true); setError("");
    const controller = new AbortController(); active.current = controller;
    try { const result = await fetchRemoteSummary(token, fetch, controller.signal); if (active.current === controller) setData(result); }
    catch { if (active.current === controller) { setData(null); setError("Could not load the summary. Check the token and connection."); } }
    finally { if (active.current === controller) { active.current = null; setBusy(false); } }
  };
  return <main><h1>Getrix remote summary</h1>
    <p>Read-only summary. Counts may cover only part of the download list.</p>
    {!secure ? <p role="alert">HTTPS is required.</p> : null}
    <label>Access token <input type="password" value={token} autoComplete="off" onChange={(e) => setToken(e.target.value)} /></label>
    <button type="button" disabled={busy || !secure || !/^[a-f0-9]{64}$/.test(token)} onClick={() => void refresh()}>{busy ? "Loading…" : "Refresh summary"}</button>
    <button type="button" onClick={clear}>Clear token</button>
    {error ? <p role="alert">{error}</p> : null}{data ? <RemoteSummary data={data} /> : null}
  </main>;
}
