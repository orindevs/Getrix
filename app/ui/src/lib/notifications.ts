// Local in-app notifications (bell panel). No server/Firebase/OneSignal:
// entries come from on-device events — app-update auto-check (on open +
// daily background job), yt-dlp auto-update, download completed/failed.
// Persisted in localStorage; system notifications are posted separately
// by the native layer for the same events.
import { useEffect, useState } from "react";

export type AppNotification = {
  id: string;
  kind: "update" | "ytdlp" | "completed" | "failed" | "info";
  title: string;
  body: string;
  at: number;
  read: boolean;
  /** Dedupe key: same key never creates a second entry. */
  key: string;
};

const STORAGE_KEY = "getrix-notifications";
const MAX = 100;
const listeners = new Set<() => void>();

function load(): AppNotification[] {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    const parsed = raw ? JSON.parse(raw) : [];
    return Array.isArray(parsed) ? parsed.filter((n) => n && n.id && n.title) : [];
  } catch { return []; }
}

let cache: AppNotification[] = load();

function persist() {
  try { localStorage.setItem(STORAGE_KEY, JSON.stringify(cache.slice(0, MAX))); } catch { /* ignore */ }
  listeners.forEach((fn) => fn());
}

export function pushNotification(
  kind: AppNotification["kind"], title: string, body: string, key?: string,
): void {
  const dedupe = key ?? `${kind}:${title}:${body}`;
  const existing = cache.find((n) => n.key === dedupe);
  if (existing && Date.now() - existing.at < 10 * 60_000) return;
  if (existing) cache = cache.filter((n) => n.key !== dedupe);
  cache = [{
    id: `${Date.now()}-${Math.random().toString(36).slice(2, 8)}`,
    kind, title, body, at: Date.now(), read: false, key: dedupe,
  }, ...cache].slice(0, MAX);
  persist();
}

export function markAllRead(): void {
  if (cache.every((n) => n.read)) return;
  cache = cache.map((n) => ({ ...n, read: true }));
  persist();
}

export function clearNotifications(): void {
  cache = [];
  persist();
}

export function useNotifications(): { items: AppNotification[]; unread: number } {
  const [, setTick] = useState(0);
  useEffect(() => {
    const fn = () => setTick((t) => t + 1);
    listeners.add(fn);
    return () => { listeners.delete(fn); };
  }, []);
  return { items: cache, unread: cache.filter((n) => !n.read).length };
}

export function relativeTime(at: number): string {
  const mins = Math.floor((Date.now() - at) / 60000);
  if (mins < 1) return "Just now";
  if (mins < 60) return `${mins}m ago`;
  const hours = Math.floor(mins / 60);
  if (hours < 24) return `${hours}h ago`;
  const days = Math.floor(hours / 24);
  return days === 1 ? "Yesterday" : `${days}d ago`;
}
