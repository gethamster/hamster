import { useEffect, useId, useRef, useState } from "react";
import { X } from "lucide-react";
import { request, post } from "./api";
import { toast } from "./components/ui/sonner";
import { runAction } from "./run-action";
import "./uncertain-line.css";
import { Button } from "./components/ui/button";
import { Field, FieldLabel } from "./components/ui/field";
import { Input } from "./components/ui/input";
import { Textarea } from "./components/ui/textarea";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { LoadingPulse } from "./components/LoadingPulse";
import { describeChange, changeDetail, canUndo, names } from "./vocabulary-feed.mjs";
import { failedReadOutcome, userMessage } from "./api-errors.mjs";

type Change = { id: string; termId: string; operation: string; origin: string; summary: Record<string, any>; evidenceCount: number; at: string; by: string; undoneAt?: string | null; undoneBy?: string | null };
type Status = { paused: boolean; capture: boolean; lastRunAt?: string | null; nextDueAt?: string | null; held: { name: string; reason: string }[]; runs: { runId: string; mode: string; state: string; createdAt: string; summary?: any }[] };
type Draft = { preferred: string; aliases: string[]; avoid: { name: string; reason: string }[]; definition: string };

/** The Vocabulary changed feed: every applied change, with Undo, Not a term and Correct. */
export function VocabularyChanges({ projectId, onClose, onOpenTerm, active = true }: { projectId: string; active?: boolean; onClose: () => void; onOpenTerm: (id: string) => void }) {
  const [changes, setChanges] = useState<Change[] | null>(null);
  const [canEdit, setCanEdit] = useState(false);
  const [status, setStatus] = useState<Status | null>(null);
  const [error, setError] = useState("");
  const [correctError, setCorrectError] = useState("");
  const [pending, setPending] = useState("");
  // Undo or Not a term whose outcome is not known, said above the feed until the next action or a read issued after the
  // outcome (`after`, a count of reads issued) answers. Correct's stays at its form.
  const [uncertain, setUncertain] = useState<{ message: string; after: number } | null>(null);
  const reads = useRef(0);
  const [correcting, setCorrecting] = useState<Change | null>(null);
  const [reload, setReload] = useState(0);
  const shown = useRef(changes);
  shown.current = changes;
  const afterAction = useRef(false);
  useEffect(() => {
    const started = afterAction.current;
    afterAction.current = false;
    if (!active) return;
    const controller = new AbortController();
    const issued = ++reads.current;
    void Promise.all([
      request<{ changes: Change[]; canEdit: boolean }>(`/api/v1/projects/${projectId}/vocabulary/changes`, { signal: controller.signal }),
      request<Status>(`/api/v1/projects/${projectId}/vocabulary`, { signal: controller.signal }),
    ]).then(([loaded, current]) => { if (controller.signal.aborted) return; setChanges(loaded.changes); setCanEdit(loaded.canEdit); setStatus(current); setError(""); setUncertain(line => line && issued > line.after ? null : line); })
      .catch(failure => {
        if (controller.signal.aborted) return;
        const outcome = failedReadOutcome(failure, { shown: !!shown.current, started });
        if (outcome === "refused") { setChanges(null); setStatus(null); setCanEdit(false); setError(userMessage(failure, "The vocabulary feed is unavailable. Refresh the page.")); }
        else if (outcome === "in-place") setError(userMessage(failure, "The vocabulary feed is unavailable. Refresh the page."));
        else if (outcome === "toast") toast.warning("Change saved, but the latest vocabulary changes could not be loaded. Refresh to see them.", { id: "vocabulary:reload", description: userMessage(failure, "The vocabulary feed is unavailable. Refresh the page.") });
      });
    return () => controller.abort();
  }, [projectId, reload, active]);
  async function act(key: string, operation: "undo" | "not_a_term" | "correct", path: string, draft?: Draft) {
    setPending(key); setCorrectError(""); setUncertain(null);
    try {
      // Correct is a form: any failure of it, an unknown outcome too, stays at the form. Undo and Not a term are buttons: a
      // failure toasts, an unknown outcome shows above the feed.
      if (await runAction(() => post(path, draft ?? {}), {
        toastId: operation === "correct" ? undefined : "vocabulary:action", onFormError: setCorrectError,
        onUncertain: operation === "correct" ? undefined : message => setUncertain({ message, after: reads.current }),
        describe: failure => userMessage(failure, "The change was not saved. Refresh the page."),
      }) !== "ok") return;
      setCorrecting(null);
      afterAction.current = true;
      setReload(v => v + 1);
    } finally { setPending(""); }
  }
  return <section className="vocabulary-changes grid gap-3" aria-label="Vocabulary changed">
    <div className="docked-page-heading"><PanelContentHeader title="Vocabulary changed" /><Button variant="ghost" size="icon-sm" aria-label="Close vocabulary changes" onClick={onClose}><X size={16} /></Button></div>
    {status && <p className="muted-note" role="status">
      {status.paused ? "Learning is paused for this project." : `Learning is on${status.lastRunAt ? `; last run ${new Date(status.lastRunAt).toLocaleString()}` : ""}.`}
      {status.held.length > 0 && ` Waiting for shared use: ${status.held.map(h => h.name).join(", ")}.`}
    </p>}
    {error && <p role="alert">{error}</p>}
    {uncertain && <p className="uncertain-line" role="alert">{uncertain.message}</p>}
    {!changes && !error && <LoadingPulse label="Loading…" />}
    {changes?.length === 0 && <p className="muted-note">No vocabulary changes yet.</p>}
    <ol role="list" className="vocabulary-feed m-0 grid list-none gap-3 p-0">{(changes ?? []).map(change => <li key={change.id} className="grid gap-2 border-b pb-3 data-[undone=true]:opacity-60" data-undone={change.undoneAt ? "true" : undefined}>
      <div className="grid gap-1">
        <Button variant="link" size="inline" className="justify-start text-left whitespace-normal" onClick={() => onOpenTerm(change.termId)}>{describeChange(change)}</Button>
        {changeDetail(change) && <p className="muted-note">{changeDetail(change)}</p>}
        <p className="text-xs text-muted-foreground"><time dateTime={change.at}>{new Date(change.at).toLocaleString()}</time>
          {change.evidenceCount > 0 && <> · from {change.evidenceCount} piece{change.evidenceCount === 1 ? "" : "s"} of evidence</>}
          {change.undoneAt && <> · undone by {change.undoneBy}</>}</p>
      </div>
      {canEdit && <div className="flex flex-wrap gap-2">
        {canUndo(change, canEdit) && <Button size="sm" variant="secondary" disabled={!!pending} onClick={() => void act(`undo:${change.id}`, "undo", `/api/v1/projects/${projectId}/vocabulary/changes/${change.id}/undo`)}>Undo</Button>}
        {!change.undoneAt && change.operation !== "not_a_term" && <Button size="sm" variant="ghost" disabled={!!pending} onClick={() => void act(`nat:${change.id}`, "not_a_term", `/api/v1/projects/${projectId}/vocabulary/terms/${change.termId}/not-a-term`)}>Not a term</Button>}
        {!change.undoneAt && <Button size="sm" variant="ghost" disabled={!!pending} onClick={() => { setCorrectError(""); setCorrecting(change); }}>Correct</Button>}
      </div>}
      {correcting?.id === change.id && <CorrectForm change={change} pending={!!pending} error={correctError} onCancel={() => { setCorrectError(""); setCorrecting(null); }}
        onSave={draft => void act(`correct:${change.id}`, "correct", `/api/v1/projects/${projectId}/vocabulary/terms/${change.termId}/correct`, draft)} />}
    </li>)}</ol>
  </section>;
}

function CorrectForm({ change, pending, error, onSave, onCancel }: { change: Change; pending: boolean; error: string; onSave: (draft: Draft) => void; onCancel: () => void }) {
  const [preferred, setPreferred] = useState(change.summary.preferred || "");
  const [aliases, setAliases] = useState("");
  const [avoid, setAvoid] = useState("");
  const [definition, setDefinition] = useState(change.summary.definition || "");
  const errorId = useId();
  return <form className="vocabulary-correct grid gap-3" aria-describedby={error ? errorId : undefined} onSubmit={event => { event.preventDefault(); onSave({ preferred, aliases: names(aliases), avoid: names(avoid).map(name => ({ name, reason: "Corrected by a person." })), definition }); }}>
    <Field className="gap-1.5"><FieldLabel htmlFor={`${errorId}-use`} className="text-xs">Use</FieldLabel><Input id={`${errorId}-use`} autoFocus value={preferred} onChange={event => setPreferred(event.target.value)} required maxLength={64} /></Field>
    <Field className="gap-1.5"><FieldLabel htmlFor={`${errorId}-aliases`} className="text-xs">Also called</FieldLabel><Input id={`${errorId}-aliases`} value={aliases} onChange={event => setAliases(event.target.value)} placeholder="comma separated" /></Field>
    <Field className="gap-1.5"><FieldLabel htmlFor={`${errorId}-avoid`} className="text-xs">Never say</FieldLabel><Input id={`${errorId}-avoid`} value={avoid} onChange={event => setAvoid(event.target.value)} placeholder="comma separated" /></Field>
    <Field className="gap-1.5"><FieldLabel htmlFor={`${errorId}-means`} className="text-xs">Means</FieldLabel><Textarea id={`${errorId}-means`} className="pointer-coarse:text-base" value={definition} onChange={event => setDefinition(event.target.value)} required maxLength={600} /></Field>
    {error && <p id={errorId} role="alert" className="text-sm text-destructive">{error}</p>}
    <div className="flex flex-wrap gap-2"><Button size="sm" type="submit" disabled={pending}>Save correction</Button><Button size="sm" variant="ghost" type="button" onClick={onCancel}>Cancel</Button></div>
  </form>;
}
