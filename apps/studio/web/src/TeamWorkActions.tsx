import { useRef, useState } from "react";
import { ConfirmInline } from "@/components/ConfirmInline";
import type { ThreadCommand } from "./api";
import { userMessage } from "./api-errors.mjs";
import type { KnowledgeProposal } from "./thread-shapes";

/** Where stop is offered: the composer while the work moves and the draft is empty, Shared work while stoppable work is still. */
export type StopSurface = "composer" | "summary";

export type TeamWorkActions = {
  pending: boolean;
  error: string;
  confirmingStop: boolean;
  requestStop: () => void;
  cancelStop: () => void;
  stop: () => Promise<void>;
  decide: (proposal: KnowledgeProposal, action: "accept" | "reject") => Promise<void>;
};

export function useTeamWorkActions(command: ThreadCommand, stopSurface: StopSurface | null): TeamWorkActions {
  const [pending, setPending] = useState(false);
  const [error, setError] = useState("");
  const [confirmingOn, setConfirmingOn] = useState<StopSurface | null>(null);
  const inFlight = useRef(false);
  // A confirmation belongs to the stop it was opened from: when that stop goes away, so does it.
  if (confirmingOn && confirmingOn !== stopSurface && !inFlight.current) setConfirmingOn(null);
  async function run(action: () => Promise<unknown>, fallback: string) {
    if (inFlight.current) return;
    inFlight.current = true;
    setPending(true); setError("");
    try { await action(); }
    catch (error) { setError(userMessage(error, fallback)); }
    finally { inFlight.current = false; setPending(false); }
  }
  return {
    pending,
    error,
    confirmingStop: confirmingOn !== null && confirmingOn === stopSurface,
    requestStop: () => { if (!inFlight.current && stopSurface) setConfirmingOn(stopSurface); },
    cancelStop: () => { if (!inFlight.current) setConfirmingOn(null); },
    stop: () => run(async () => {
      await command("stop");
      setConfirmingOn(null);
    }, "The work could not be stopped. Refresh the page."),
    decide: (proposal: KnowledgeProposal, action: "accept" | "reject") => run(
      () => command("accept_knowledge", { fileId: proposal.fileId, revision: proposal.revision, action }),
      "The decision could not be recorded. Refresh the page.",
    ),
  };
}

/** The stop warning, shown in a stop's popover. A failed stop keeps it open with its error. */
export function WorkStopConfirmation({ actions }: { actions: TeamWorkActions }) {
  return <>
    {actions.error && <p className="field-error mb-3" role="alert">{actions.error}</p>}
    <ConfirmInline label="Stop this work" message="Stop this work? Its environment is deleted, unpushed changes are lost, and its agent takes no more messages."
      confirmLabel="Stop work" busy={actions.pending} onConfirm={() => void actions.stop()} onCancel={actions.cancelStop} />
  </>;
}
