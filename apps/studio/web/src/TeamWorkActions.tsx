import { useRef, useState } from "react";
import { ConfirmInline } from "@/components/ConfirmInline";
import type { ThreadCommand } from "./api";
import { userMessage } from "./api-errors.mjs";
import type { KnowledgeProposal } from "./thread-shapes";

export type TeamWorkActions = {
  pending: boolean;
  error: string;
  confirmingStop: boolean;
  requestStop: () => void;
  cancelStop: () => void;
  stop: () => Promise<void>;
  decide: (proposal: KnowledgeProposal, action: "accept" | "reject") => Promise<void>;
};

export function useTeamWorkActions(command: ThreadCommand): TeamWorkActions {
  const [pending, setPending] = useState(false);
  const [error, setError] = useState("");
  const [confirmingStop, setConfirmingStop] = useState(false);
  const inFlight = useRef(false);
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
    confirmingStop,
    requestStop: () => { if (!inFlight.current) setConfirmingStop(true); },
    cancelStop: () => { if (!inFlight.current) setConfirmingStop(false); },
    stop: () => run(async () => {
      await command("stop");
      setConfirmingStop(false);
    }, "The work could not be stopped. Refresh the page."),
    decide: (proposal: KnowledgeProposal, action: "accept" | "reject") => run(
      () => command("accept_knowledge", { fileId: proposal.fileId, revision: proposal.revision, action }),
      "The decision could not be recorded. Refresh the page.",
    ),
  };
}

/** The stop warning, shown in the composer's stop popover. A failed stop keeps it open with its error. */
export function WorkStopConfirmation({ actions }: { actions: TeamWorkActions }) {
  return <>
    {actions.error && <p className="field-error mb-3" role="alert">{actions.error}</p>}
    <ConfirmInline label="Stop this work" message="Stop this work? Its environment is deleted, unpushed changes are lost, and its agent takes no more messages."
      confirmLabel="Stop work" busy={actions.pending} onConfirm={() => void actions.stop()} onCancel={actions.cancelStop} />
  </>;
}
