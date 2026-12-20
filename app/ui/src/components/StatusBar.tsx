import { useEffect, useMemo, useRef, useState } from "react";
import { formatBytes, formatSpeed } from "../lib/format";
import { useStore } from "../lib/store";
import { useTranslation } from "react-i18next";

export function StatusBar() {
  const { t } = useTranslation();
  const downloads = useStore((s) => s.downloads);
  const total = useStore((s) => s.total);
  const diskFreeBytes = useStore((s) => s.diskFreeBytes);
  const refreshDiskFree = useStore((s) => s.refreshDiskFree);
  const safeMode = useStore((s) => s.safeMode);
  const settings = useStore((s) => s.settings);
  const checkedIds = useStore((s) => s.checkedIds);

  useEffect(() => {
    const id = window.setInterval(() => void refreshDiskFree(), 60_000);
    return () => window.clearInterval(id);
  }, [refreshDiskFree]);

  const { active, queued, completed, failed, totalSpeed, speedUnknown } = useMemo(() => {
    let a = 0;
    let q = 0;
    let c = 0;
    let f = 0;
    let speed = 0;
    let unknown = false;
    for (const d of downloads) {
      if (d.state === "downloading" || d.state === "probing") {
        a += 1;
        if (d.speedBps === null) unknown = true;
        else speed += d.speedBps;
      } else if (d.state === "queued") q += 1;
      else if (d.state === "completed") c += 1;
      else if (d.state === "failed") f += 1;
    }
    return { active: a, queued: q, completed: c, failed: f, totalSpeed: speed, speedUnknown: unknown };
  }, [downloads]);

  // Compact summary of the checked (multi-selected) rows.
  const selection = useMemo(() => {
    if (checkedIds.length === 0) return null;
    const rows = downloads.filter((d) => checkedIds.includes(d.id));
    let known = 0;
    let anyUnknown = false;
    for (const r of rows) {
      if (r.size === null) anyUnknown = true;
      else known += r.size;
    }
    const size =
      !anyUnknown && known > 0 ? formatBytes(known)
      : anyUnknown && known > 0 ? `≥${formatBytes(known)}`
      : null;
    return { count: checkedIds.length, size };
  }, [checkedIds, downloads]);

  // Polite live region: announce terminal-count changes only (not every tick).
  const [announcement, setAnnouncement] = useState("");
  const prevCounts = useRef({ completed, failed });
  useEffect(() => {
    const prev = prevCounts.current;
    if (prev.completed === completed && prev.failed === failed) return;
    const parts: string[] = [];
    if (completed > prev.completed) {
      const n = completed - prev.completed;
      parts.push(`${n} download${n === 1 ? "" : "s"} completed`);
    }
    if (failed > prev.failed) {
      const n = failed - prev.failed;
      parts.push(`${n} download${n === 1 ? "" : "s"} failed`);
    }
    if (parts.length > 0) setAnnouncement(parts.join(". "));
    prevCounts.current = { completed, failed };
  }, [completed, failed]);

  const incomplete = total > downloads.length;

  return (
    <footer className="statusbar">
      <span aria-live="polite" role="status" className="visually-hidden">{announcement}</span>
      <span><span className="num">{active}</span> {incomplete ? t("status.loaded_active") : t("status.active")}</span>
      <span><span className="num">{queued}</span> {incomplete ? t("status.loaded_queued") : t("status.queued")}</span>
      {selection ? (
        <span className="sel-summary">
          {selection.size
            ? t("status.selected_summary", { count: selection.count, size: selection.size })
            : t("status.selected", { count: selection.count })}
        </span>
      ) : null}
      {safeMode ? <span className="safe-badge">{t("status.safe_mode")}</span> : null}
      {settings?.max_parallel === 0 ? <span>{t("status.global_parallel")}</span> : null}
      <span className="spacer" />
      <span>{t("status.speed")} <span className="num">{speedUnknown ? "—" : formatSpeed(totalSpeed)}</span></span>
      <span>{t("status.disk_free")} <span className="num">{diskFreeBytes !== null ? formatBytes(diskFreeBytes) : "—"}</span></span>
    </footer>
  );
}
