import { useRef, useState } from "react";
import { Button } from "@/components/ui/button";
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

export function WorkStopConfirmation({ actions }: { actions: TeamWorkActions }) {
  if (!actions.confirmingStop) return null;
  return <p>Stopping ends this work for good: its environment is deleted, so changes not pushed are lost, and its delivery agent takes no more messages.{" "}
    <Button type="button" variant="destructive" disabled={actions.pending} onClick={() => void actions.stop()}>Stop work</Button>{" "}
    <Button type="button" variant="outline" disabled={actions.pending} onClick={actions.cancelStop}>Keep working</Button></p>;
}
