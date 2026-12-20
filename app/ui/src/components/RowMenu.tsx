import * as ContextMenu from "@radix-ui/react-context-menu";
import * as DropdownMenu from "@radix-ui/react-dropdown-menu";
import { toast } from "sonner";
import i18n from "../i18n";
import { useStore } from "../lib/store";
import { plainError, plainErrorLine } from "../lib/plainError";
import { errText, getTransport } from "../lib/transport";
import type { ViewDownload } from "../lib/types";
import { CheckIcon, ChevronRightIcon } from "./icons";
import { useTranslation } from "react-i18next";

export function stateLabel(d: ViewDownload): string {
  const t = (k: string) => i18n.t(`rowmenu.${k}`);
  switch (d.state) {
    case "downloading": return t("state_downloading");
    case "probing": return t("state_probing");
    case "queued": return t("state_queued");
    case "paused": return t("state_paused");
    case "merging": return t("state_merging");
    case "verifying": return t("state_verifying");
    case "completed": return t("state_completed");
    case "failed": return d.error ? plainErrorLine(d.error) : t("state_failed");
    case "cancelled": return t("state_cancelled");
  }
}

async function copyText(text: string, fullUrl = false) {
  try {
    await navigator.clipboard.writeText(text);
    if (fullUrl) toast.success(i18n.t("rowmenu.full_url_copied"), { description: i18n.t("rowmenu.url_may_be_private") });
    else toast.success(i18n.t("common.copied"));
  } catch (e) {
    toast.error(errText(e));
  }
}

/** Shared download actions for the row context menu and the "More" menu. */
export function DownloadMenuItems({ download, kind }: { download: ViewDownload; kind: "context" | "dropdown" }) {
  const { t: tr } = useTranslation();
  const queues = useStore((s) => s.queues);
  const pause = useStore((s) => s.pause);
  const resume = useStore((s) => s.resume);
  const cancel = useStore((s) => s.cancel);
  const remove = useStore((s) => s.remove);
  const askConfirm = useStore((s) => s.askConfirm);
  const setSelected = useStore((s) => s.setSelected);
  const t = getTransport();

  const run = (fn: () => Promise<unknown>) => () => {
    fn().catch((e) => {
      const p = plainError(e);
      toast.error(p.title, {
        description: p.detail,
        ...(p.retryable ? { action: { label: "Retry", onClick: () => run(fn)() } } : {}),
      });
    });
  };

  const Item = kind === "context" ? ContextMenu.Item : DropdownMenu.Item;
  const Sep = kind === "context" ? ContextMenu.Separator : DropdownMenu.Separator;
  const Sub = kind === "context" ? ContextMenu.Sub : DropdownMenu.Sub;
  const SubTrigger = kind === "context" ? ContextMenu.SubTrigger : DropdownMenu.SubTrigger;
  const SubContent = kind === "context" ? ContextMenu.SubContent : DropdownMenu.SubContent;

  const isActive = download.state === "downloading" || download.state === "probing";
  const isPaused = download.state === "paused";
  const isFailed = download.state === "failed";
  const isCancelled = download.state === "cancelled";
  const filePath = download.filename ? `${download.save_path}/${download.filename}` : download.save_path;

  const moveToQueue = (queueId: string) =>
    run(async () => {
      await t.command("move_to_queue", { id: download.id, queue_id: queueId });
      toast.success(tr("rowmenu.moved_queue"));
    });

  return (
    <>
      <Item className="menu-item" onSelect={() => useStore.getState().openDownload(download.id)}>
        {tr("rowmenu.open_details")} <span className="mi-key">Alt+Enter</span>
      </Item>
      <Item className="menu-item" disabled={download.state !== "completed"} onSelect={run(() => t.openFile(download.id))}>
        Open <span className="mi-key">Enter</span>
      </Item>
      <Item className="menu-item" onSelect={run(() => t.revealInFolder(download.id))}>
        {tr("rowmenu.reveal")} <span className="mi-key">Ctrl+Enter</span>
      </Item>
      <Sep className="menu-sep" />
      <Item className="menu-item" onSelect={() => void copyText(download.url, true)}>{tr("rowmenu.copy_url")}</Item>
      <Item className="menu-item" onSelect={() => void copyText(filePath)}>{tr("rowmenu.copy_path")}</Item>
      <Sep className="menu-sep" />
      {isActive ? (
        <Item className="menu-item" onSelect={run(() => pause(download.id))}>{tr("rowmenu.pause")} <span className="mi-key">Space</span></Item>
      ) : null}
      {isPaused || isCancelled ? (
        <Item className="menu-item" onSelect={run(() => resume(download.id))}>{tr("rowmenu.resume")} <span className="mi-key">Space</span></Item>
      ) : null}
      {isFailed ? (
        <Item className="menu-item" onSelect={run(() => resume(download.id))}>{tr("rowmenu.retry")}</Item>
      ) : null}
      {isActive || isPaused ? (
        <Item className="menu-item" onSelect={run(() => cancel(download.id))}>{tr("rowmenu.cancel")}</Item>
      ) : null}
      <Sub>
        <SubTrigger className="menu-item">
          {tr("rowmenu.move_queue")} <span className="mi-key"><ChevronRightIcon width={12} height={12} /></span>
        </SubTrigger>
        <SubContent className="menu-content">
          {queues.map((q) => (
            <Item key={q.id} className="menu-item" onSelect={moveToQueue(q.id)}>
              <span className="mi-check">{download.queue_id === q.id ? <CheckIcon width={12} height={12} /> : null}</span>
              {q.name}
            </Item>
          ))}
        </SubContent>
      </Sub>
      <Sub>
        <SubTrigger className="menu-item">
          {tr("rowmenu.speed_limit")} <span className="mi-key"><ChevronRightIcon width={12} height={12} /></span>
        </SubTrigger>
        <SubContent className="menu-content">
          {[
            { label: tr("rowmenu.speed_unlimited"), bps: 0 },
            { label: "10 MB/s", bps: 10_000_000 },
            { label: "5 MB/s", bps: 5_000_000 },
            { label: "1 MB/s", bps: 1_000_000 },
          ].map((opt) => (
            <Item key={opt.bps} className="menu-item" onSelect={run(async () => {
              await t.command("set_speed_limit", { id: download.id, speed_limit_bps: opt.bps });
              toast.success(tr("rowmenu.speed_limit_set", { label: opt.label }));
            })}>
              <span className="mi-check">{(download.speed_limit_bps ?? 0) === opt.bps ? <CheckIcon width={12} height={12} /> : null}</span>
              {opt.label}
            </Item>
          ))}
        </SubContent>
      </Sub>
      <Sub>
        <SubTrigger className="menu-item">
          {tr("rowmenu.priority")} <span className="mi-key"><ChevronRightIcon width={12} height={12} /></span>
        </SubTrigger>
        <SubContent className="menu-content">
          {[
            { label: tr("rowmenu.priority_high"), value: 1 },
            { label: tr("rowmenu.priority_normal"), value: 0 },
            { label: tr("rowmenu.priority_low"), value: -1 },
          ].map((opt) => (
            <Item key={opt.value} className="menu-item" onSelect={run(async () => {
              await t.command("set_priority", { id: download.id, priority: opt.value });
              toast.success(tr("rowmenu.priority_set", { label: opt.label }));
            })}>
              <span className="mi-check">{download.priority === opt.value ? <CheckIcon width={12} height={12} /> : null}</span>
              {opt.label}
            </Item>
          ))}
        </SubContent>
      </Sub>
      <Sep className="menu-sep" />
      <Item
        className="menu-item"
        onSelect={() => {
          setSelected(download.id);
          window.dispatchEvent(new CustomEvent("getrix:open-details"));
        }}
      >
        Properties <span className="mi-key">Ctrl+I</span>
      </Item>
      <Item className="menu-item" onSelect={() => {
        // Spec: list-only removal → 8s undo toast (no confirm).
        void remove([download.id], false).catch((e) => toast.error(errText(e)));
      }}>
        Remove from list <span className="mi-key">Del</span>
      </Item>
      <Item
        className="menu-item is-danger"
        onSelect={() =>
          askConfirm({
            title: tr("rowmenu.confirm_delete_title"),
            body: tr("rowmenu.confirm_delete_body", { name: download.name }),
            confirmLabel: tr("rowmenu.confirm_delete_label"),
            danger: true,
            onConfirm: () => void remove([download.id], true).catch((e) => toast.error(errText(e))),
          })
        }
      >
        Delete file…
      </Item>
    </>
  );
}
