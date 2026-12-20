// Display-only building block for a future remote view. It does not fetch,
// authenticate, bind a server, or enable remote access.
export interface RemoteSummaryData {
  observed: number;
  queued: number;
  active: number;
  paused: number;
  completed: number;
  failed: number;
  cancelled: number;
  downloaded_bytes: number;
  known_size_bytes: number;
  unknown_sizes: number;
}

const fields: (keyof RemoteSummaryData)[] = ["observed", "queued", "active", "paused", "completed", "failed", "cancelled", "downloaded_bytes", "known_size_bytes", "unknown_sizes"];

/** Reject invalid or imprecise payloads rather than presenting misleading data. */
export function parseRemoteSummary(input: unknown): RemoteSummaryData | null {
  if (typeof input !== "object" || input === null || Array.isArray(input)) return null;
  const obj = input as Record<string, unknown>;
  if (Object.keys(obj).length !== fields.length || fields.some((field) => !Number.isSafeInteger(obj[field]) || (obj[field] as number) < 0)) return null;
  const s = obj as unknown as RemoteSummaryData;
  if (s.observed > 1000 || s.unknown_sizes > s.observed || s.queued + s.active + s.paused + s.completed + s.failed + s.cancelled !== s.observed) return null;
  return Object.fromEntries(fields.map((field) => [field, s[field]])) as unknown as RemoteSummaryData;
}

export function RemoteSummary({ data }: { data: RemoteSummaryData }) {
  const labels: Array<[string, number]> = [["Queued", data.queued], ["Active", data.active], ["Paused", data.paused], ["Completed", data.completed], ["Failed", data.failed], ["Cancelled", data.cancelled]];
  return <section aria-label="Download summary">
    <p>Summary of {data.observed} observed downloads; the list may be incomplete.</p>
    <dl>{labels.map(([label, value]) => <div key={label}><dt>{label}</dt><dd>{value.toLocaleString()}</dd></div>)}</dl>
    <p>Downloaded: {data.downloaded_bytes.toLocaleString()} bytes. Known size: {data.known_size_bytes.toLocaleString()} bytes; {data.unknown_sizes.toLocaleString()} sizes unknown.</p>
  </section>;
}
