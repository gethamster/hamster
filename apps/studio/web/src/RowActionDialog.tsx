import { useState } from "react";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import { Label } from "@/components/ui/label";
import { runAction } from "./run-action";

/** One editable field of a row action's message, already filled in. */
export type ComposeField = { key: string; label: string; value: string; maxLength: number; multiline?: boolean; placeholder?: string };
/** What a row action will send, shown for the sender to read, edit and confirm. */
export type Compose = { heading: string; summary: string; sendLabel: string; fields: ComposeField[]; send: (values: Record<string, string>) => Promise<unknown> };

/** The one dialog behind Nudge and Send for review: shows exactly what will be sent. A failure stays here,
 * with the typed text kept, and Send is ready again; success closes it. */
export function RowActionDialog({ compose, onClose }: { compose: Compose | null; onClose: () => void }) {
  return <Dialog open={compose !== null} onOpenChange={open => { if (!open) onClose(); }}>
    {compose && <ComposeForm key={compose.heading + compose.summary} compose={compose} onClose={onClose} />}
  </Dialog>;
}

function ComposeForm({ compose, onClose }: { compose: Compose; onClose: () => void }) {
  const [values, setValues] = useState(() => Object.fromEntries(compose.fields.map(field => [field.key, field.value])));
  const [sending, setSending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const submit = async () => {
    setSending(true);
    setError(null);
    const outcome = await runAction(() => compose.send(values), { onFormError: setError, onUncertain: setError });
    setSending(false);
    if (outcome === "ok") onClose();
  };
  return <DialogContent className="sm:max-w-md" onClick={event => event.stopPropagation()}>
    <form className="grid gap-4" onSubmit={event => { event.preventDefault(); void submit(); }}>
      <DialogHeader>
        <DialogTitle>{compose.heading}</DialogTitle>
        <DialogDescription>{compose.summary}</DialogDescription>
      </DialogHeader>
      {compose.fields.map(field => <div key={field.key} className="grid gap-1.5">
        <Label htmlFor={`compose-${field.key}`}>{field.label}</Label>
        {field.multiline
          ? <Textarea id={`compose-${field.key}`} rows={4} placeholder={field.placeholder} maxLength={field.maxLength} value={values[field.key]} disabled={sending} onChange={event => setValues({ ...values, [field.key]: event.target.value })} />
          : <Input id={`compose-${field.key}`} placeholder={field.placeholder} maxLength={field.maxLength} value={values[field.key]} disabled={sending} onChange={event => setValues({ ...values, [field.key]: event.target.value })} />}
      </div>)}
      {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
      <DialogFooter>
        <Button type="button" variant="outline" disabled={sending} onClick={onClose}>Cancel</Button>
        <Button type="submit" disabled={sending}>{sending ? "Sending…" : compose.sendLabel}</Button>
      </DialogFooter>
    </form>
  </DialogContent>;
}
