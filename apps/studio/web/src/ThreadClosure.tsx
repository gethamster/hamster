import { useState } from "react";
import { Menu } from "@base-ui/react/menu";
import { MoreVertical } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Label } from "@/components/ui/label";
import { Textarea } from "@/components/ui/textarea";
import { request, type ThreadCommand } from "./api";
import { ActionMenuContent } from "./components/ActionMenuContent";
import type { ThreadStatus } from "./thread-shapes";

type Reason = "finished" | "replaced" | "dropped";
const REASONS: [Reason, string][] = [["finished", "Finished"], ["replaced", "Replaced by another thread"], ["dropped", "Dropped"]];

/** The thread this one follows from, shown under the thread's title (decision 3b0dca1d). */
export function FollowsFrom({ from }: { from?: { id: string; title: string } | null }) {
  if (!from) return null;
  return <p className="text-sm text-muted-foreground">Follows from <a className="underline underline-offset-2" href={`#thread=${encodeURIComponent(from.id)}`}>{from.title}</a></p>;
}

/**
 * Close or Reopen: the only statuses set by hand, offered to the thread's owner or a project admin
 * (`canClose`; the server checks it again). Both take a reason. The thread page shows a button.
 * A list row keeps the same dialog behind its overflow menu.
 */
export function ThreadClosure({ threadId, orgId, projectId, status, canClose, command, onDone, size = "sm", trigger = "button" }: {
  threadId: string; orgId?: string; projectId?: string | null; status?: ThreadStatus; canClose?: boolean;
  command: ThreadCommand; onDone?: () => void;
  /** Button size on the thread page. */
  size?: "xs" | "sm";
  /** `menu` is the list row's ⋮. It opens this same dialog. */
  trigger?: "button" | "menu";
}) {
  const [open, setOpen] = useState(false);
  const [reason, setReason] = useState<Reason>("finished");
  const [note, setNote] = useState("");
  const [replacedBy, setReplacedBy] = useState("");
  const [threads, setThreads] = useState<{ id: string; title: string }[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  if (!canClose || !status) return null;
  const closed = status.key === "closed";

  async function chooseReason(next: Reason) {
    setReason(next);
    if (next !== "replaced" || threads || !orgId) return;
    try {
      const listed = await request<{ id: string; title: string }[]>(`/api/v1/threads?orgId=${encodeURIComponent(orgId)}${projectId ? `&projectId=${encodeURIComponent(projectId)}` : ""}`);
      setThreads(listed.filter(thread => thread.id !== threadId).map(({ id, title }) => ({ id, title })));
    } catch { setThreads([]); setError("The other threads could not be listed. Try again."); }
  }

  async function submit() {
    setBusy(true); setError(null);
    try {
      if (closed) await command("reopen", { reason: note });
      else await command("close", { reason, note: note.trim() || null, replacedBy: reason === "replaced" ? replacedBy || null : null });
      setOpen(false); setNote(""); onDone?.();
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : "The thread did not change. Try again.");
    } finally { setBusy(false); }
  }

  const ready = closed ? note.trim().length > 0 : reason !== "replaced" || replacedBy !== "";
  const label = closed ? "Reopen" : "Close";
  const openDialog = () => { setError(null); setOpen(true); };
  return <>
    {trigger === "menu" ? <Menu.Root>
      <Menu.Trigger render={<Button variant="ghost" size="icon-sm" className="text-muted-foreground hover:text-foreground" />}
        aria-label="Thread actions" title="Thread actions">
        <MoreVertical size={16} aria-hidden="true" />
      </Menu.Trigger>
      <ActionMenuContent label="Thread actions" side="bottom" align="end">
        <Menu.Item className="action-menu-item" onClick={openDialog}>{label}</Menu.Item>
      </ActionMenuContent>
    </Menu.Root> : <Button variant="outline" size={size} onClick={openDialog}>{label}</Button>}
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>{closed ? "Reopen this thread" : "Close this thread"}</DialogTitle>
          <DialogDescription>{closed
            ? "It reads from its work again. Say why it reopens."
            : "Closed is the end of the thread. New related work then starts a new thread that follows from it."}</DialogDescription>
        </DialogHeader>
        {!closed && <fieldset className="grid gap-2">
          <legend className="mb-1 text-sm font-medium">Why</legend>
          {REASONS.map(([value, label]) => <label key={value} className="flex items-center gap-2 text-sm">
            <input type="radio" name={`close-reason-${threadId}`} value={value} checked={reason === value} onChange={() => void chooseReason(value)} />{label}
          </label>)}
          {reason === "replaced" && <select aria-label="The thread that replaces it" className="h-8 rounded-md border bg-background px-2 text-sm" value={replacedBy} onChange={event => setReplacedBy(event.target.value)}>
            <option value="">{threads ? "Choose the thread" : "Loading threads…"}</option>
            {(threads ?? []).map(thread => <option key={thread.id} value={thread.id}>{thread.title}</option>)}
          </select>}
        </fieldset>}
        <div className="grid gap-1">
          <Label htmlFor={`closure-note-${threadId}`}>{closed ? "Reason" : "Note (optional)"}</Label>
          <Textarea id={`closure-note-${threadId}`} maxLength={500} value={note} onChange={event => setNote(event.target.value)} />
        </div>
        {error && <p className="text-sm text-destructive" role="alert">{error}</p>}
        <DialogFooter>
          <Button variant="ghost" onClick={() => setOpen(false)}>Cancel</Button>
          <Button disabled={!ready || busy} onClick={() => void submit()}>{closed ? "Reopen" : "Close thread"}</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  </>;
}
