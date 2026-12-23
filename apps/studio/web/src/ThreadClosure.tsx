import { useRef, useState } from "react";
import { Ban, Check, ChevronDown, RotateCcw } from "lucide-react";
import { cn } from "cn";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { DropdownMenu, DropdownMenuContent, DropdownMenuGroup, DropdownMenuItem, DropdownMenuLabel, DropdownMenuSeparator, DropdownMenuTrigger } from "@/components/ui/dropdown-menu";
import { Label } from "@/components/ui/label";
import { NativeSelect } from "@/components/ui/native-select";
import { Textarea } from "@/components/ui/textarea";
import { request, type ThreadCommand } from "./api";
import { userMessage } from "./api-errors.mjs";
import { toast } from "./components/ui/sonner";
import type { ThreadStatus } from "./thread-shapes";
import { threadUrl } from "./navigation.mjs";
import { statusTone } from "./thread-list-presentation.mjs";

type Reason = "finished" | "replaced" | "dropped";
const REASONS: [Reason, string][] = [["finished", "Finished"], ["replaced", "Replaced by another thread"], ["dropped", "Dropped"]];

/** The thread this one follows from, shown under the thread's title (decision 3b0dca1d). */
export function FollowsFrom({ from }: { from?: { id: string; title: string } | null }) {
  if (!from) return null;
  return <p className="text-sm text-muted-foreground">Follows from <a className="underline underline-offset-2" href={threadUrl({ thread: from.id })}>{from.title}</a></p>;
}

/**
 * Close or Reopen: the only statuses set by hand, offered to the thread's owner or a project admin
 * (`canClose`; the server checks it again). Both take a reason. The thread page and list row share this status pill and dialog.
 */
export function ThreadClosure({ threadId, orgId, projectId, status, canClose, command, onDone, size = "sm" }: {
  threadId: string; orgId?: string; projectId?: string | null; status?: ThreadStatus; canClose?: boolean;
  command: ThreadCommand; onDone?: () => void;
  /** Button size on the thread page or list row. */
  size?: "xs" | "sm";
}) {
  const triggerRef = useRef<HTMLButtonElement | null>(null);
  const [menuOpen, setMenuOpen] = useState(false);
  const [open, setOpen] = useState(false);
  const [reason, setReason] = useState<Reason>("finished");
  const [note, setNote] = useState("");
  const [replacedBy, setReplacedBy] = useState("");
  const [threads, setThreads] = useState<{ id: string; title: string }[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  if (!canClose || !status) return null;
  const closed = status.key === "closed";
  const label = closed ? status.label : "Open";

  async function chooseReason(next: Reason) {
    setReason(next);
    if (next !== "replaced" || threads || !orgId) return;
    try {
      const listed = await request<{ id: string; title: string }[]>(`/api/v1/threads?orgId=${encodeURIComponent(orgId)}${projectId ? `&projectId=${encodeURIComponent(projectId)}` : ""}`);
      setThreads(listed.filter(thread => thread.id !== threadId).map(({ id, title }) => ({ id, title })));
    } catch { setThreads([]); setError("The other threads could not be listed. Try again."); }
  }

  async function submit() {
    if (busy) return;
    setBusy(true); setError(null);
    const submittedNote = note;
    const submittedReason = reason;
    const submittedReplacedBy = replacedBy;
    setOpen(false);
    setNote("");
    try {
      if (closed) await command("reopen", { reason: submittedNote });
      else await command("close", { reason: submittedReason, note: submittedNote.trim() || null, replacedBy: submittedReason === "replaced" ? submittedReplacedBy || null : null });
      onDone?.();
    } catch (failure) {
      const message = userMessage(failure, "The thread did not change. Try again.");
      setError(message);
      toast.error(message, { id: `threads:closure:${threadId}` });
    } finally { setBusy(false); }
  }

  const ready = closed ? note.trim().length > 0 : reason !== "replaced" || replacedBy !== "";
  const openCloseDialog = (nextReason: Reason) => {
    setError(null);
    setMenuOpen(false);
    setOpen(true);
    void chooseReason(nextReason);
  };
  const openReopenDialog = () => {
    setError(null);
    setMenuOpen(false);
    setOpen(true);
  };
  return <>
    <DropdownMenu open={menuOpen} onOpenChange={setMenuOpen}>
      <DropdownMenuTrigger
        render={
          <Button
            ref={triggerRef}
            variant="outline"
            size={size}
            disabled={busy}
            className={cn("gap-1.5", size === "sm" && "h-7")}
          />
        }
        aria-label={`Thread status: ${label}`}
      >
        <span
          className={cn(
            "size-1.5 shrink-0 rounded-full",
            closed && statusTone(status.key, status.closed) !== "done" ? "bg-muted-foreground/60" : "bg-success",
          )}
          aria-hidden="true"
        />
        <span>{label}</span>
        <ChevronDown className="size-3 text-muted-foreground" aria-hidden="true" />
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" side="bottom" className="w-auto min-w-44">
        {closed ? (
          <>
            {status.detail && status.detail !== status.label && (
              <>
                <DropdownMenuGroup>
                  <DropdownMenuLabel className="truncate">{status.detail}</DropdownMenuLabel>
                </DropdownMenuGroup>
                <DropdownMenuSeparator />
              </>
            )}
            <DropdownMenuItem disabled={busy} onClick={openReopenDialog}>
              <RotateCcw aria-hidden="true" />
              <span>Reopen thread</span>
            </DropdownMenuItem>
          </>
        ) : (
          <>
            <DropdownMenuItem disabled={busy} onClick={() => openCloseDialog("finished")}>
              <Check aria-hidden="true" />
              <span>Mark as finished</span>
            </DropdownMenuItem>
            <DropdownMenuItem disabled={busy} onClick={() => openCloseDialog("replaced")}>
              <RotateCcw aria-hidden="true" />
              <span>Mark as replaced</span>
            </DropdownMenuItem>
            <DropdownMenuSeparator />
            <DropdownMenuItem variant="destructive" disabled={busy} onClick={() => openCloseDialog("dropped")}>
              <Ban aria-hidden="true" />
              <span>Drop thread</span>
            </DropdownMenuItem>
          </>
        )}
      </DropdownMenuContent>
    </DropdownMenu>
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogContent className="sm:max-w-md" finalFocus={triggerRef}>
        <DialogHeader>
          <DialogTitle>{closed ? "Reopen this thread" : "Close this thread"}</DialogTitle>
          <DialogDescription>{closed
            ? "It reads from its work again. Say why it reopens."
            : "Closed is the end of the thread. New related work then starts a new thread that follows from it."}</DialogDescription>
        </DialogHeader>
        {!closed && <fieldset className="grid min-w-0 gap-2">
          <legend className="mb-1 text-sm font-medium">Why</legend>
          {REASONS.map(([value, label]) => <label key={value} className="flex items-center gap-2 text-sm">
            <input type="radio" name={`close-reason-${threadId}`} value={value} checked={reason === value} onChange={() => void chooseReason(value)} />{label}
          </label>)}
          {reason === "replaced" && <NativeSelect size="sm" aria-label="The thread that replaces it" wrapperClassName="w-full min-w-0 max-w-full" className="rounded-md bg-background" value={replacedBy} onChange={event => setReplacedBy(event.target.value)}>
            <option value="">{threads ? "Choose the thread" : "Loading threads…"}</option>
            {(threads ?? []).map(thread => <option key={thread.id} value={thread.id}>{thread.title}</option>)}
          </NativeSelect>}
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
