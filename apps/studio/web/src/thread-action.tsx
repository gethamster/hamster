import { createContext, useContext, useRef, useState } from "react";
import { X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { runAction, type ActionOutcome, type RunActionOptions } from "./run-action";
import { lastIssued } from "./thread-requests.mjs";
import "./uncertain-line.css";

/** Where an uncertain outcome is said: under an open thread's header, or under the sidebar's pins. */
export type UncertainScope = { kind: "thread"; threadId: string } | { kind: "pins" };
/** One action's uncertain outcome in one scope. `after` is the scope's counter when it was said (a
 * thread: the latest thread request ticket, `thread-requests.mjs`; the pins: the thread-list polls
 * issued), so only a read issued after it settles it; `null` when no read on this screen can. */
type UncertainLine = { scope: UncertainScope; action: string; message: string; after: number | null };
/** `runAction`'s options for a no-form action, whose `toastId` also names its line. `settledBy`:
 * a later read of the scope shows the action's effect (`"read"`), or no read here can (`"nothing"`). */
type ScopedActionOptions = RunActionOptions & { toastId: string; settledBy?: "read" | "nothing" };

/** The page's uncertain lines (`App.tsx` owns one and provides it). A line stays until the same
 * action is tried again in its scope, a read issued after it settles it, the person leaves its
 * thread, or the person dismisses it; clearing one never clears another. */
type UncertainLinesStore = {
  lines: UncertainLine[];
  dismiss: (scope: UncertainScope, action: string) => void;
  /** Runs a no-form action from `scope`: its failure toasts under `toastId`, which its next success
   * dismisses; an outcome that may have gone through shows in `scope`'s line, never as a toast. */
  run: (scope: UncertainScope, work: () => Promise<unknown>, options: ScopedActionOptions) => Promise<ActionOutcome>;
  /** A read of thread `threadId`, issued as `ticket`, answered: it settles that thread's lines said before it. */
  threadRead: (threadId: string, ticket: number) => void;
  /** A thread-list poll is issued; resolves its number. */
  listPollIssued: () => number;
  /** Thread-list poll `poll` answered: it settles the pins' lines said before it. */
  listPolled: (poll: number) => void;
  /** The person is on `threadId` (or on no thread): other threads' lines go. */
  onThread: (threadId: string | null) => void;
  clear: () => void;
};

const sameScope = (a: UncertainScope, b: UncertainScope) =>
  a.kind === "pins" ? b.kind === "pins" : b.kind === "thread" && a.threadId === b.threadId;
const otherThan = (scope: UncertainScope, action: string) => (line: UncertainLine) => !(sameScope(line.scope, scope) && line.action === action);

export function useUncertainLines(): UncertainLinesStore {
  const [lines, setLines] = useState<UncertainLine[]>([]);
  const listPolls = useRef(0);
  const retain = (predicate: (line: UncertainLine) => boolean) =>
    setLines(current => {
      if (!current.length) return current;
      const next = current.filter(predicate);
      return next.length === current.length ? current : next;
    });
  const dismiss = (scope: UncertainScope, action: string) => retain(otherThan(scope, action));
  return {
    lines,
    dismiss,
    run(scope, work, { settledBy = "read", ...options }) {
      dismiss(scope, options.toastId);
      // `after` is taken when the outcome is said, so a read sent while the action was in flight cannot settle it.
      return runAction(work, { ...options, onUncertain: message => {
        const after = settledBy === "nothing" ? null : scope.kind === "thread" ? lastIssued() : listPolls.current;
        setLines(current => [...current.filter(otherThan(scope, options.toastId)), { scope, action: options.toastId, message, after }]);
      } });
    },
    threadRead(threadId, ticket) {
      retain(line => !(line.scope.kind === "thread" && line.scope.threadId === threadId && line.after !== null && ticket > line.after));
    },
    listPollIssued: () => ++listPolls.current,
    listPolled(poll) {
      retain(line => !(line.scope.kind === "pins" && line.after !== null && poll > line.after));
    },
    onThread(threadId) {
      retain(line => line.scope.kind === "pins" || line.scope.threadId === threadId);
    },
    clear: () => setLines(current => current.length ? [] : current),
  };
}
export const UncertainLinesContext = createContext<UncertainLinesStore | null>(null);
/** The scope of the actions below it: the open thread. */
export const ThreadScopeContext = createContext<UncertainScope | null>(null);

/** Runs a no-form action of the open thread (`UncertainLinesStore.run` in the thread's scope);
 * outside a thread it is `runAction`. Resolves its outcome. */
export function useThreadAction() {
  const store = useContext(UncertainLinesContext);
  const scope = useContext(ThreadScopeContext);
  return (work: () => Promise<unknown>, options: ScopedActionOptions) => store && scope ? store.run(scope, work, options) : runAction(work, options);
}

/** The uncertain lines said in `scope` (the open thread's when omitted), each with Dismiss. */
export function UncertainLines({ scope: given, className }: { scope?: UncertainScope; className: string }) {
  const store = useContext(UncertainLinesContext);
  const open = useContext(ThreadScopeContext);
  const scope = given ?? open;
  if (!store || !scope) return null;
  return <>{store.lines.filter(line => sameScope(line.scope, scope)).map(line => <p key={line.action} className={`uncertain-line ${className}`} role="alert">
    <span>{line.message}</span>
    <Button type="button" variant="ghost" size="icon-xs" aria-label="Dismiss" title="Dismiss" onClick={() => store.dismiss(scope, line.action)}>
      <X size={12} aria-hidden="true" />
    </Button>
  </p>)}</>;
}
