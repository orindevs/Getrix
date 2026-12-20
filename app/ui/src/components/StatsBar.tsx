import * as DropdownMenu from "@radix-ui/react-dropdown-menu";
import { useMemo } from "react";
import { formatBytes, formatEta, formatSpeed } from "../lib/format";
import { useStore } from "../lib/store";
import { useEasedNumber } from "../lib/useEasedNumber";
import { Button } from "./Button";
import { CheckIcon, ChevronDownIcon, PauseIcon, PlayIcon, TrashIcon } from "./icons";
import { useTranslation } from "react-i18next";

function splitUnit(s: string): [string, string] {
  const i = s.indexOf(" ");
  return i < 0 ? [s, ""] : [s.slice(0, i), s.slice(i + 1)];
}

/**
 * P1: the old StatTrio band + Toolbar row merged into one slim strip.
 * Stats ride inline as muted hairline chips next to the bulk actions,
 * freeing roughly a full row of vertical space for the download list.
 * Same numbers, same honesty rules (unknown totals render as "—" via
 * the formatters), same actions and sort menu as before.
 */
function StatChips() {
  const { t } = useTranslation();
  const downloads = useStore((s) => s.downloads);
  const total = useStore((s) => s.total);
  const stats = useMemo(() => {
    let speed = 0;
    let speedUnknown = total > downloads.length;
    let left = 0;
    let leftUnknown = total > downloads.length;
    let etaUnknown = total > downloads.length;
    let nextEta: number | null = null;
    for (const d of downloads) {
      if (d.state === "downloading" || d.state === "probing") {
        if (d.speedBps === null) speedUnknown = true;
        else speed += d.speedBps;
        if (d.etaSeconds === null) etaUnknown = true;
        else if (nextEta === null || d.etaSeconds < nextEta) nextEta = d.etaSeconds;
      }
      if (d.state === "downloading" || d.state === "probing" || d.state === "queued") {
        if (d.size === null) leftUnknown = true;
        else left += Math.max(0, d.size - d.downloaded);
      }
    }
    return { speed: speedUnknown ? null : speed, left: leftUnknown ? null : left, nextEta: etaUnknown ? null : nextEta };
  }, [downloads, total]);

  const easedSpeed = useEasedNumber(stats.speed);
  const [speedNum, speedUnit] = splitUnit(formatSpeed(easedSpeed));
  const [leftNum, leftUnit] = splitUnit(formatBytes(stats.left));

  return (
    <div className="stat-chips" aria-label={t("status.totals")}>
      <span className="stat-chip">
        <span className="stat-chip-label">{t("status.speed")}</span>
        <span className="stat-chip-value">{speedNum}{speedUnit ? <span className="stat-chip-unit">{speedUnit}</span> : null}</span>
      </span>
      <span className="stat-chip">
        <span className="stat-chip-label">{t("status.remaining")}</span>
        <span className="stat-chip-value">{leftNum}{leftUnit ? <span className="stat-chip-unit">{leftUnit}</span> : null}</span>
      </span>
      <span className="stat-chip">
        <span className="stat-chip-label">{t("status.next_eta")}</span>
        <span className="stat-chip-value">{formatEta(stats.nextEta)}</span>
      </span>
    </div>
  );
}

function sortKeyLabel(k: SortKey): string {
  switch (k) {
    case "created": return "toolbar.sort_created";
    case "name": return "toolbar.sort_name";
    case "size": return "toolbar.sort_size";
    case "progress": return "toolbar.sort_progress";
    case "speed": return "toolbar.sort_speed";
    case "state": return "toolbar.sort_status";
  }
}

export type SortKey = "created" | "name" | "size" | "progress" | "speed" | "state";
export const SORT_LABELS: Record<SortKey, string> = {
  created: "Date added",
  name: "Name",
  size: "Size",
  progress: "Progress",
  speed: "Speed",
  state: "Status",
};

interface ToolbarProps {
  sort: SortKey;
  sortDir: 1 | -1;
  onSort: (k: SortKey) => void;
  onRemove: () => void;
}

export function StatToolbar({ sort, sortDir, onSort, onRemove }: ToolbarProps) {
  const { t } = useTranslation();
  const downloads = useStore((s) => s.downloads);
  const checkedIds = useStore((s) => s.checkedIds);
  const selectedId = useStore((s) => s.selectedId);
  const pauseAll = useStore((s) => s.pauseAll);
  const resumeAll = useStore((s) => s.resumeAll);
  const bulkAction = useStore((s) => s.bulkAction);

  const hasActive = downloads.some((d) => d.state === "downloading" || d.state === "probing");
  const hasResumable = downloads.some((d) => d.state === "paused" || d.state === "failed" || d.state === "cancelled");
  const limited = downloads.some((d) => d.speed_limit_bps > 0);
  const removeTarget = checkedIds.length > 0 ? checkedIds.length : selectedId ? 1 : 0;

  return (
    <div className="toolbar toolbar--slim">
      <Button size="sm" disabled={!hasActive || bulkAction !== null} title={bulkAction ? t("toolbar.bulk_busy") : undefined} onClick={() => void pauseAll()}>
        <PauseIcon width={16} height={16} /> {t("toolbar.pause_all")}
      </Button>
      <Button size="sm" disabled={!hasResumable || bulkAction !== null} title={bulkAction ? t("toolbar.bulk_busy") : undefined} onClick={() => void resumeAll()}>
        <PlayIcon width={16} height={16} /> {t("toolbar.resume_all")}
      </Button>
      <Button size="sm" disabled={removeTarget === 0} onClick={onRemove}>
        <TrashIcon width={16} height={16} /> {t("toolbar.remove")}{removeTarget > 1 ? ` (${removeTarget})` : ""}
      </Button>
      {limited ? <span className="limited">{t("toolbar.limited")}</span> : null}
      <span className="toolbar-divider" aria-hidden="true" />
      <StatChips />
      <div className="spacer" />
      <DropdownMenu.Root>
        <DropdownMenu.Trigger asChild>
          <Button size="sm" variant="ghost">
            {t("toolbar.sorted_by", { by: t(sortKeyLabel(sort)) })}{sortDir === -1 ? " ↓" : " ↑"} <ChevronDownIcon width={16} height={16} />
          </Button>
        </DropdownMenu.Trigger>
        <DropdownMenu.Portal>
          <DropdownMenu.Content className="menu-content" align="end" sideOffset={4}>
            {(Object.keys(SORT_LABELS) as SortKey[]).map((k) => (
              <DropdownMenu.Item key={k} className="menu-item" onSelect={() => onSort(k)}>
                <span className="mi-check">{sort === k ? <CheckIcon width={16} height={16} /> : null}</span>
                {t(sortKeyLabel(k))}
                {sort === k ? <span className="mi-key">{sortDir === 1 ? "asc" : "desc"}</span> : null}
              </DropdownMenu.Item>
            ))}
          </DropdownMenu.Content>
        </DropdownMenu.Portal>
      </DropdownMenu.Root>
    </div>
  );
}
