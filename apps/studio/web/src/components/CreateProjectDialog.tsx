import { useId, useRef, useState, type FormEvent } from "react";
import { post } from "../api";
import { userMessage } from "../api-errors.mjs";
import { useAuth } from "../auth/AuthBoundary";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";

export function CreateProjectDialog({
  open,
  onOpenChange,
  orgId,
  onCreated,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  orgId: string;
  onCreated: (id: string) => void;
}) {
  const [busy, setBusy] = useState(false);

  return (
    <Dialog open={open} onOpenChange={next => { if (!busy) onOpenChange(next); }}>
      {open && (
        <CreateProjectForm
          orgId={orgId}
          busy={busy}
          onBusyChange={setBusy}
          onCreated={onCreated}
          onClose={() => onOpenChange(false)}
        />
      )}
    </Dialog>
  );
}

function CreateProjectForm({
  orgId,
  busy,
  onBusyChange,
  onCreated,
  onClose,
}: {
  orgId: string;
  busy: boolean;
  onBusyChange: (busy: boolean) => void;
  onCreated: (id: string) => void;
  onClose: () => void;
}) {
  const { refresh } = useAuth();
  const [name, setName] = useState("");
  const [error, setError] = useState("");
  const created = useRef<string | null>(null);
  const inputRef = useRef<HTMLInputElement>(null);
  const inputId = useId();
  const errorId = useId();

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (busy) return;
    const trimmed = name.trim();
    if (!trimmed) {
      setError("Enter a project name.");
      inputRef.current?.focus();
      return;
    }
    onBusyChange(true);
    setError("");
    try {
      if (!created.current) {
        const project = await post<{ id: string }>(
          `/api/v1/admin/organizations/${encodeURIComponent(orgId)}/projects`,
          { name: trimmed },
        );
        created.current = project.id;
      }
      onCreated(created.current);
      await refresh();
      onClose();
    } catch (failure) {
      setError(userMessage(failure));
    } finally {
      onBusyChange(false);
    }
  }

  return (
    <DialogContent className="sm:max-w-sm" initialFocus={inputRef} aria-describedby={undefined}>
      <form noValidate className="grid gap-4" aria-busy={busy} onSubmit={submit}>
        <DialogHeader>
          <DialogTitle>New project</DialogTitle>
        </DialogHeader>
        <div className="grid gap-1.5">
          <Label htmlFor={inputId}>Name</Label>
          <Input
            ref={inputRef}
            id={inputId}
            name="name"
            autoFocus
            required
            maxLength={200}
            value={name}
            disabled={busy || !!created.current}
            aria-invalid={error ? true : undefined}
            aria-describedby={error ? errorId : undefined}
            onChange={event => {
              setName(event.target.value);
              if (error) setError("");
            }}
          />
          {error && <p id={errorId} role="alert" className="text-sm text-destructive">{error}</p>}
        </div>
        <DialogFooter>
          <Button type="button" variant="outline" disabled={busy} onClick={onClose}>Cancel</Button>
          <Button type="submit" disabled={busy}>
            {busy ? (created.current ? "Opening…" : "Creating…") : created.current ? "Continue" : "Create"}
          </Button>
        </DialogFooter>
      </form>
    </DialogContent>
  );
}
