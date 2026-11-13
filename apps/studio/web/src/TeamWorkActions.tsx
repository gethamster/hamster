import { useRef, useState } from "react";
import { Menu } from "@base-ui/react/menu";
import { MoreVertical, Square } from "lucide-react";
import { ConfirmInline } from "@/components/ConfirmInline";
import { Button } from "@/components/ui/button";
import { ActionMenuContent } from "./components/ActionMenuContent";
import { ConfirmPopover } from "./components/ConfirmPopover";
import type { ThreadCommand } from "./api";
import { isTransientError, userMessage } from "./api-errors.mjs";
import { useThreadAction } from "./thread-action";
import type { KnowledgeProposal } from "./thread-shapes";

/** Where stop is offered: the thread's own composer while the work moves and the draft is empty, otherwise the header menu. */
export type StopSurface = "composer" | "header";

export type TeamWorkActions = {
  /** A proposal decision is in flight. */
  pending: boolean;
  /** A stop is in flight. Stop and decisions are unrelated, so each has its own guard. */
  stopping: boolean;
  /** Where stop is shown: where an open confirmation was opened, otherwise where it is offered. */
  stopSurface: StopSurface | null;
  confirmingStop: boolean;
  requestStop: () => void;
  cancelStop: () => void;
  stop: () => Promise<void>;
  decide: (proposal: KnowledgeProposal, action: "accept" | "reject") => Promise<void>;
};

/**
 * `offered` is where stop is offered now; `stoppable` is whether the viewer may still stop the work.
 * An open confirmation keeps its stop where it was opened (so its anchor stays mounted) while the
 * work is stoppable, even if the work stops moving or its status goes out of date; it closes when
 * the person closes it, when the stop succeeds, or when the work can no longer be stopped.
 */
export function useTeamWorkActions(command: ThreadCommand, offered: StopSurface | null, stoppable: boolean): TeamWorkActions {
  const [pending, setPending] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [confirmingOn, setConfirmingOn] = useState<StopSurface | null>(null);
  const deciding = useRef(false);
  const stopInFlight = useRef(false);
  const runThreadAction = useThreadAction();
  if (confirmingOn && !stoppable && !stopInFlight.current) setConfirmingOn(null);
  const open = stoppable ? confirmingOn : null;
  const stopSurface = open ?? (stoppable ? offered : null);
  /** One action at a time per guard, synchronously, so repeated clicks send one request. A failure
   * toasts under `toastId`; an uncertain outcome shows under the thread's header (`useThreadAction`).
   * Resolves the failure, if there was one. */
  async function run(guard: { current: boolean }, setBusy: (busy: boolean) => void, action: () => Promise<unknown>, toastId: string, fallback: string) {
    if (guard.current) return;
    guard.current = true;
    setBusy(true);
    let failure: unknown;
    try { await runThreadAction(action, toastId, cause => { failure = cause; return userMessage(cause, fallback); }); }
    finally { guard.current = false; setBusy(false); }
    return failure;
  }
  return {
    pending,
    stopping,
    stopSurface,
    confirmingStop: open !== null,
    requestStop: () => { if (!stopInFlight.current && stopSurface) setConfirmingOn(stopSurface); },
    cancelStop: () => { if (!stopInFlight.current) setConfirmingOn(null); },
    stop: async () => {
      const failure = await run(stopInFlight, setStopping, async () => {
        await command("stop");
        setConfirmingOn(null);
      }, "work:stop", "The work could not be stopped. Refresh the page.");
      // An outcome not known closes the confirmation: its sentence is in the line under the
      // thread's header, which the header menu's confirmation would cover.
      if (isTransientError(failure)) setConfirmingOn(null);
    },
    decide: async (proposal: KnowledgeProposal, action: "accept" | "reject") => { await run(
      deciding, setPending,
      () => command("accept_knowledge", { fileId: proposal.fileId, revision: proposal.revision, action }),
      "work:proposal-decision",
      "The decision could not be recorded. Refresh the page.",
    ); },
  };
}

/** The stop warning, shown in a stop's popover. A failed stop toasts and keeps it open, so its
 * Stop work is the retry; an outcome not known closes it (`stop`). */
export function WorkStopConfirmation({ actions }: { actions: TeamWorkActions }) {
  return <>
    <ConfirmInline label="Stop this work" message="Stop this work? Its environment is deleted, unpushed changes are lost, and its agent takes no more messages."
      confirmLabel="Stop work" busy={actions.stopping} onConfirm={() => void actions.stop()} onCancel={actions.cancelStop} />
  </>;
}

/**
 * The thread header's overflow menu, for rare actions on the whole thread: today only stopping
 * work where the composer offers no stop. Its trigger is Hamster Studio's row-overflow trigger (see
 * docs/implementation.md); the stop confirmation opens from it.
 */
export function ThreadActionsMenu({ actions }: { actions: TeamWorkActions }) {
  const trigger = useRef<HTMLButtonElement>(null);
  return <>
    <Menu.Root>
      <Menu.Trigger ref={trigger} render={<Button variant="ghost" size="icon-sm" className="text-muted-foreground hover:text-foreground" />}
        aria-label="Thread actions" title="Thread actions" disabled={actions.stopping}>
        <MoreVertical size={16} aria-hidden="true" />
      </Menu.Trigger>
      <ActionMenuContent label="Thread actions" side="bottom" align="end">
        <Menu.Item className="action-menu-item" data-tone="destructive" onClick={actions.requestStop}>
          <Square size={16} aria-hidden="true" />Stop work
        </Menu.Item>
      </ActionMenuContent>
    </Menu.Root>
    <ConfirmPopover button={trigger} open={actions.confirmingStop}
      onOpenChange={open => open ? actions.requestStop() : actions.cancelStop()} label="Stop work" side="bottom" align="end">
      <WorkStopConfirmation actions={actions} />
    </ConfirmPopover>
  </>;
}
