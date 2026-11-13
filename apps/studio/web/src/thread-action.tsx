import { createContext, useContext } from "react";
import { runAction } from "./run-action";

/** Where an open thread says the uncertain outcome of a no-form action: one line under its header
 * (`App.tsx` holds it; the next good read of the thread, or the next action, clears it). */
export type ThreadActionOutcome = { report: (message: string) => void; clear: () => void };
export const ThreadActionOutcomeContext = createContext<ThreadActionOutcome | null>(null);

/** Runs a no-form action of the open thread: its failure toasts under `toastId`, which its next
 * success dismisses; an outcome that may have gone through (`isTransientError`) shows in the line
 * under the thread's header instead, never as a toast. Starting it clears that line. `describe`
 * words a failure, as in `runAction`. Resolves whether it succeeded. */
export function useThreadAction() {
  const outcome = useContext(ThreadActionOutcomeContext);
  return (work: () => Promise<unknown>, toastId: string, describe?: (failure: unknown) => string) => {
    outcome?.clear();
    return runAction(work, { toastId, onUncertain: outcome?.report, describe });
  };
}

/** The line under a thread's header with an uncertain outcome's sentence. */
export function ThreadUncertainLine({ message }: { message: string }) {
  return message ? <p className="thread-uncertain" role="alert">{message}</p> : null;
}
