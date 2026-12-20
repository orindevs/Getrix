/** Inspect stored request headers without exposing their values in the UI. */
export function headerNames(raw: string | null): { names: string[]; unreadable: boolean } {
  if (!raw) return { names: [], unreadable: false };
  try {
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      return { names: [], unreadable: true };
    }
    return { names: Object.keys(parsed), unreadable: false };
  } catch {
    return { names: [], unreadable: true };
  }
}
