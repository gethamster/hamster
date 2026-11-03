import { Popover } from "@base-ui/react/popover";
import { useEffect, useId, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { ArrowLeft, Ellipsis, Network, Send, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { ChatComposer } from "./ChatComposer";
import "./thread-navigation.css";
import { PillPicker } from "./PillPicker";
import { ListRow } from "./ListRow";
import { overlayPositioning } from "./overlay";

type HierarchyChoice = { id: string; title: string };
export type ThreadHierarchyControl = {
  kind: string; parents: HierarchyChoice[]; children: HierarchyChoice[];
  availableChildren: HierarchyChoice[]; moveTargets: HierarchyChoice[];
  onAdd: (childId: string) => void; onRemove: (childId: string) => void;
  onMove: (childId: string, parentId: string) => void;
  onCreate: (() => void) | null;
};

type ThreadNode = { id: string; title: string; parentId: string | null };
type Result = void | Promise<void>;
const errorText = (error: unknown) =>
  error instanceof Error ? error.message : "Something went wrong. Try again.";

export function ThreadBackButton({
  current,
  nodes,
  onOpen,
  flush = false,
}: {
  current: ThreadNode;
  nodes: ThreadNode[];
  onOpen: (id: string) => void;
  flush?: boolean;
}) {
  const parent = nodes.find((node) => node.id === current.parentId);
  if (!parent) return null;
  return (
    <Button
      type="button"
      variant="ghost"
      size="icon-sm"
      className={flush ? "thread-back-flush" : undefined}
      title={`Back to ${parent.title}`}
      aria-label={`Back to ${parent.title}`}
      onClick={() => onOpen(parent.id)}
    >
      <ArrowLeft aria-hidden="true" />
    </Button>
  );
}

export function ThreadNavigation({
  current,
  nodes,
  onOpen,
  hierarchy,
}: {
  current: ThreadNode;
  nodes: ThreadNode[];
  onOpen: (id: string) => void;
  hierarchy?: ThreadHierarchyControl;
}) {
  const [open, setOpen] = useState(false);
  const [managing, setManaging] = useState<string | null>(null);
  const children = nodes.filter((node) => node.parentId === current.id);
  const conversations = children.filter(child => !hierarchy?.children.some(member => member.id === child.id));
  const empty = !hierarchy?.parents.length && !hierarchy?.children.length && !hierarchy?.availableChildren.length && !hierarchy?.onCreate && !conversations.length;
  useEffect(() => { setOpen(false); setManaging(null); }, [current.id]);
  return (
    <Popover.Root open={open && (!!hierarchy || children.length > 0)} onOpenChange={setOpen}>
      <Popover.Trigger
        render={<Button variant="ghost" size="icon-sm" />}
        title={hierarchy ? "Thread structure" : "Sub-threads"}
        aria-label={hierarchy ? "Thread structure" : "Sub-threads"}
        disabled={!hierarchy && !children.length}
      >
        <Network aria-hidden="true" />
      </Popover.Trigger>
      <Popover.Portal>
        <Popover.Positioner {...overlayPositioning} align="end" className="thread-navigation-positioner">
          <Popover.Popup className="overlay-surface thread-navigation-popover" aria-label={hierarchy ? "Thread structure" : "Sub-threads"}>
            {hierarchy?.parents.length ? <div className="thread-navigation-children">
              <div className="thread-navigation-label">Parents</div>
              {hierarchy.parents.map(parent => <ListRow key={parent.id} icon={<ArrowLeft size={14} />} title={parent.title}
                onClick={() => { setOpen(false); onOpen(parent.id); }} />)}
            </div> : null}
            {hierarchy && <>
              {hierarchy.children.length > 0 && <div className="thread-navigation-children">
                <div className="thread-navigation-label">{hierarchy.kind === "goal" ? "Initiatives" : "Briefs"}</div>
                {hierarchy.children.map(child => <div key={child.id}>
                  <div className="thread-membership-row">
                    <ListRow icon={<Network size={16} />} title={child.title} onClick={() => { setOpen(false); onOpen(child.id); }} />
                    <Button size="icon-sm" variant="ghost" aria-label={`Manage ${child.title}`} onClick={() => setManaging(managing === child.id ? null : child.id)}><Ellipsis size={14} /></Button>
                  </div>
                  {managing === child.id && <div className="thread-membership-actions">
                    {hierarchy.moveTargets.length > 0 && <PillPicker ariaLabel={`Move ${child.title}`} value="" options={[{value: "", label: "Move to…"}, ...hierarchy.moveTargets.map(target => ({value: target.id, label: target.title}))]} onChange={id => { if (id) { hierarchy.onMove(child.id, id); setManaging(null); } }} />}
                    <Button size="sm" variant="ghost" onClick={() => { hierarchy.onRemove(child.id); setManaging(null); }}>Remove from {hierarchy.kind === "goal" ? "goal" : "initiative"}</Button>
                  </div>}
                </div>)}
              </div>}
              {hierarchy.availableChildren.length > 0 && <PillPicker ariaLabel="Add existing thread" value=""
                options={[{value: "", label: "Add existing…"}, ...hierarchy.availableChildren.map(child => ({value: child.id, label: child.title}))]}
                onChange={id => { if (id) hierarchy.onAdd(id); }} />}
            </>}
            {conversations.length > 0 && <div className="thread-navigation-children">
              {hierarchy && <div className="thread-navigation-label">Conversations</div>}
              {conversations.map(child => <ListRow key={child.id} icon={<Network size={16} />} title={child.title} onClick={() => { setOpen(false); onOpen(child.id); }} />)}
            </div>}
            {empty && <div className="thread-navigation-empty">No related threads.</div>}
            {hierarchy?.onCreate && <Button variant="ghost" size="sm" onClick={() => { setOpen(false); hierarchy.onCreate?.(); }}>Create {hierarchy.kind === "goal" ? "initiative" : "brief"}</Button>}
          </Popover.Popup>
        </Popover.Positioner>
      </Popover.Portal>
    </Popover.Root>
  );
}

export function ThreadMessageAction({
  currentId,
  nodes,
  onSend,
  text,
}: {
  currentId: string;
  nodes: ThreadNode[];
  onSend: (destinationId: string, text: string) => Result;
  text: string;
}) {
  const [open, setOpen] = useState(false);
  const [destination, setDestination] = useState("");
  const [message, setMessage] = useState(text);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const dialog = useRef<HTMLDialogElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const id = useId();
  const targets = nodes.filter((node) => node.id !== currentId);
  useEffect(() => {
    if (open) dialog.current?.showModal();
  }, [open]);
  const close = () => {
    if (!busy) {
      setOpen(false);
      trigger.current?.focus();
    }
  };
  return (
    <span className="thread-message-action">
      <Button
        ref={trigger}
        type="button"
        variant="ghost"
        size="icon-xs"
        aria-label="Send to thread"
        title="Send to thread"
        onClick={() => {
          setMessage(text);
          setDestination("");
          setError("");
          setOpen(true);
        }}
      >
        <Send aria-hidden="true" />
      </Button>
      {open &&
        createPortal(
          <dialog
            ref={dialog}
            className="thread-message-dialog"
            aria-labelledby={`${id}-heading`}
            onCancel={(event) => {
              event.preventDefault();
              close();
            }}
            onClick={(event) => {
              if (event.target === event.currentTarget) close();
            }}
          >
            <div className="thread-message-dialog-content">
              <div className="thread-message-dialog-heading">
                <h2 id={`${id}-heading`}>Send to thread</h2>
                <Button
                  type="button"
                  variant="ghost"
                  size="icon-sm"
                  aria-label="Close"
                  disabled={busy}
                  onClick={close}
                >
                  <X aria-hidden="true" />
                </Button>
              </div>
              <PillPicker ariaLabel="Thread" value={destination} onChange={setDestination}
                disabled={busy} autoFocus portalContainer={dialog}
                options={[{value: "", label: "Choose a thread"}, ...targets.map(node => ({
                  value: node.id, label: node.title + (node.parentId ? ` · ${nodes.find(parent => parent.id === node.parentId)?.title ?? "Sub-thread"}` : ""),
                }))]} />
              {!targets.length && (
                <div className="thread-navigation-empty">
                  Create another thread to send a message.
                </div>
              )}
              <ChatComposer
                label="Message"
                value={message}
                submitLabel={busy ? "Sending…" : "Send to thread"}
                disabled={busy || !targets.length}
                error={error}
                textareaProps={{
                  id: `${id}-message`,
                  placeholder: "Message…",
                  onChange: (event) => setMessage(event.target.value),
                  maxLength: 20000,
                }}
                onSubmit={async () => {
                  if (!targets.some((node) => node.id === destination)) {
                    setError("Choose a destination thread.");
                    return;
                  }
                  if (!message.trim()) {
                    setError("Enter a message to send.");
                    return;
                  }
                  setBusy(true);
                  setError("");
                  try {
                    await onSend(destination, message.trim());
                    setOpen(false);
                    trigger.current?.focus();
                  } catch (caught) {
                    setError(errorText(caught));
                  } finally {
                    setBusy(false);
                  }
                }}
              />
            </div>
          </dialog>,
          document.body,
        )}
    </span>
  );
}
