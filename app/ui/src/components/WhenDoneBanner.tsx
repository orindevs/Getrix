import * as Dialog from "@radix-ui/react-dialog";
import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { isTauriRuntime, errText } from "../lib/transport";
import { plainErrorLine } from "../lib/plainError";
import { Button } from "./Button";

export type WhenDoneEvent =
  | { event: "remaining"; seconds: number; action: string }
  | { event: "cancelled" }
  | { event: "dispatched" }
  | { event: "error"; message: string };

interface WhenDoneBridge {
  subscribe(cb: (event: WhenDoneEvent) => void): Promise<() => void>;
  cancel(): Promise<void>;
  listenerReady(): Promise<void>;
}
const desktopBridge: WhenDoneBridge = {
  subscribe: (cb) => listen<WhenDoneEvent>("when-done", ({ payload }) => cb(payload)),
  cancel: () => invoke("cancel_when_done"),
  listenerReady: () => invoke("when_done_listener_ready"),
};

/** This is only a display of backend state; the backend owns the timer and cancellation. */
export function WhenDoneBanner({ bridge = isTauriRuntime() ? desktopBridge : null }: { bridge?: WhenDoneBridge | null }) {
  const [seconds, setSeconds] = useState<number | null>(null);
  const [action, setAction] = useState("when-done action");
  const [error, setError] = useState<string | null>(null);
  const [cancelling, setCancelling] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const cancelInFlight = useRef(false);
  const terminalSequence = useRef(0);

  useEffect(() => {
    if (!bridge) return;
    let disposed = false;
    let unlisten: (() => void) | undefined;
    let ackTimer: number | undefined;
    void bridge.subscribe((payload) => {
      if (disposed) return;
      if (payload.event === "remaining") {
        const names: Record<string, string> = { quit_app: "Getrix will quit", sleep: "Computer will sleep", hibernate: "Computer will hibernate", shutdown: "Computer will shut down", run_command: "Configured command will run" };
        setAction(names[payload.action] ?? "When-done action");
        setSeconds(payload.seconds); setNotice(null);
      } else {
        ++terminalSequence.current;
        setSeconds(null);
        if (payload.event === "cancelled") { setError(null); setNotice(null); }
        else if (payload.event === "dispatched") { setError(null); setNotice("The action was dispatched. Completion or operating-system acceptance has not been confirmed."); }
        else { setNotice(null); setError(`The when-done action failed: ${plainErrorLine(payload.message, "Something went wrong")}`); }
      }
    }).then((fn) => {
      if (disposed) { fn(); return; }
      unlisten = fn;
      // The backend only dispatches a when-done action while this banner
      // keeps acknowledging (15 s TTL) that its countdown listener is live.
      // Ack immediately on subscribe, then every 5 s while mounted; an ack
      // failure is surfaced instead of silently self-cancelling later.
      const ack = () => {
        bridge.listenerReady().catch(() => {
          if (!disposed) setError("Unable to confirm the when-done countdown interface; any pending action will be cancelled for safety.");
        });
      };
      ack();
      ackTimer = window.setInterval(ack, 5000);
    })
      .catch(() => { if (!disposed) setError("Unable to receive when-done countdown events. Check the configured action; countdown visibility is not guaranteed."); });
    return () => { disposed = true; if (ackTimer !== undefined) window.clearInterval(ackTimer); unlisten?.(); };
  }, [bridge]);

  async function cancel() {
    if (!bridge || cancelInFlight.current) return;
    cancelInFlight.current = true; setCancelling(true);
    const sequence = terminalSequence.current;
    try {
      await bridge.cancel();
      // Only an event reports which outcome was observed; an IPC response alone
      // does not prove a cancellation won against dispatch.
    } catch (e) {
      if (sequence === terminalSequence.current) setError(`Could not confirm cancellation: ${errText(e).replace(/\.$/, "")}. The action may still run; check its status.`);
    } finally {
      cancelInFlight.current = false; setCancelling(false);
    }
  }

  return (
    <Dialog.Root open={seconds !== null || error !== null || notice !== null}>
      <Dialog.Portal>
        <Dialog.Overlay className="overlay" />
        <Dialog.Content className="dialog-content" onPointerDownOutside={(e) => e.preventDefault()}
          onEscapeKeyDown={(e) => { e.preventDefault(); if (seconds !== null && !cancelling) void cancel(); else if (seconds === null) { setError(null); setNotice(null); } }}>
          <div className="dialog-head"><Dialog.Title className="dialog-title">When downloads stop</Dialog.Title></div>
          <div className="dialog-body">
            <Dialog.Description className="dialog-desc" aria-live="polite">
              {seconds !== null ? `${action} in ${seconds} second${seconds === 1 ? "" : "s"}.` : notice ?? "The action status needs attention."}
            </Dialog.Description>
            {error ? <p role="alert">{error}</p> : null}
          </div>
          <div className="dialog-foot">
            {seconds !== null ? <Button onClick={() => void cancel()} disabled={cancelling} autoFocus>Cancel action</Button> : null}
            {error || notice ? <Button variant="ghost" onClick={() => { setError(null); setNotice(null); }}>Dismiss</Button> : null}
          </div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
