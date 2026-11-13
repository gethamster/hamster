import { useRef, useState } from "react";
import { Menu } from "@base-ui/react/menu";
import { MoreVertical, Square } from "lucide-react";
import { ConfirmInline } from "@/components/ConfirmInline";
import { Button } from "@/components/ui/button";
import { ActionMenuContent } from "./components/ActionMenuContent";
import { ConfirmPopover } from "./components/ConfirmPopover";
import type { ThreadCommand } from "./api";
import { userMessage } from "./api-errors.mjs";
import type { KnowledgeProposal } from "./thread-shapes";

/** Where stop is offered: the composer while the work moves and the draft is empty, the header menu while stoppable work is still. */
export type StopSurface = "composer" | "header";

export type TeamWorkActions = {
  pending: boolean;
  /** A proposal decision's failure. */
  error: string;
  /** A stop's failure, shown in its confirmation. */
  stopError: string;
  confirmingStop: boolean;
  requestStop: () => void;
  cancelStop: () => void;
  stop: () => Promise<void>;
  decide: (proposal: KnowledgeProposal, action: "accept" | "reject") => Promise<void>;
};

export function useTeamWorkActions(command: ThreadCommand, stopSurface: StopSurface | null): TeamWorkActions {
  const [pending, setPending] = useState(false);
  const [error, setError] = useState("");
  const [stopError, setStopError] = useState("");
  const [confirmingOn, setConfirmingOn] = useState<StopSurface | null>(null);
  const inFlight = useRef(false);
  // A confirmation belongs to the stop it was opened from: when that stop goes away, so does it.
  if (confirmingOn && confirmingOn !== stopSurface && !inFlight.current) setConfirmingOn(null);
  async function run(action: () => Promise<unknown>, report: (message: string) => void, fallback: string) {
    if (inFlight.current) return;
    inFlight.current = true;
    setPending(true); report("");
    try { await action(); }
    catch (error) { report(userMessage(error, fallback)); }
    finally { inFlight.current = false; setPending(false); }
  }
  return {
    pending,
    error,
    stopError,
    confirmingStop: confirmingOn !== null && confirmingOn === stopSurface,
    requestStop: () => { if (!inFlight.current && stopSurface) setConfirmingOn(stopSurface); },
    cancelStop: () => { if (!inFlight.current) setConfirmingOn(null); },
    stop: () => run(async () => {
      await command("stop");
      setConfirmingOn(null);
    }, setStopError, "The work could not be stopped. Refresh the page."),
    decide: (proposal: KnowledgeProposal, action: "accept" | "reject") => run(
      () => command("accept_knowledge", { fileId: proposal.fileId, revision: proposal.revision, action }),
      setError,
      "The decision could not be recorded. Refresh the page.",
    ),
  };
}

/** The stop warning, shown in a stop's popover. A failed stop keeps it open with its error. */
export function WorkStopConfirmation({ actions }: { actions: TeamWorkActions }) {
  return <>
    {actions.stopError && <p className="field-error mb-3" role="alert">{actions.stopError}</p>}
    <ConfirmInline label="Stop this work" message="Stop this work? Its environment is deleted, unpushed changes are lost, and its agent takes no more messages."
      confirmLabel="Stop work" busy={actions.pending} onConfirm={() => void actions.stop()} onCancel={actions.cancelStop} />
  </>;
}

/**
 * The thread header's overflow menu, for rare actions on the whole thread: today only stopping
 * work that is not moving. Its trigger is Hamster Studio's row-overflow trigger (see
 * docs/implementation.md); the stop confirmation opens from it.
 */
export function ThreadActionsMenu({ actions }: { actions: TeamWorkActions }) {
  const trigger = useRef<HTMLButtonElement>(null);
  return <>
    <Menu.Root>
      <Menu.Trigger ref={trigger} render={<Button variant="ghost" size="icon-sm" className="text-muted-foreground hover:text-foreground" />}
        aria-label="Thread actions" title="Thread actions" disabled={actions.pending}>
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
