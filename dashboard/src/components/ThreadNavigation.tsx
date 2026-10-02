import { Popover } from "@base-ui/react/popover";
import { useEffect, useId, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { ArrowLeft, Network, Send, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { ChatComposer } from "./ChatComposer";
import "./thread-navigation.css";
import { ThreadHierarchyFields, type ThreadKind, type HierarchyChoice } from "./ThreadHierarchyFields";

export type ThreadHierarchyControl = {
  kind: string; parentId: string | null; parents: HierarchyChoice[]; ancestors: HierarchyChoice[];
  onKind: (kind: ThreadKind) => void; onParent: (id: string | null) => void;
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
  const children = nodes.filter((node) => node.parentId === current.id);
  useEffect(() => { setOpen(false); }, [current.id]);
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
        <Popover.Positioner sideOffset={6} align="end" className="thread-navigation-positioner">
          <Popover.Popup className="thread-navigation-popover" aria-label={hierarchy ? "Thread structure" : "Sub-threads"}>
            {hierarchy && <ThreadHierarchyFields kind={hierarchy.kind} parentId={hierarchy.parentId}
              parents={hierarchy.parents} onKind={hierarchy.onKind} onParent={hierarchy.onParent} />}
            <div className="thread-navigation-children">
              {hierarchy?.ancestors.map(parent => <button key={parent.id} type="button" onClick={() => { setOpen(false); onOpen(parent.id); }}><ArrowLeft size={14} aria-hidden="true" /> {parent.title}</button>)}
              {children.map((child) => (
                <button key={child.id} type="button" onClick={() => {
                  setOpen(false);
                  onOpen(child.id);
                }}>{child.title}</button>
              ))}
            </div>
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
              <label htmlFor={`${id}-destination`}>Thread</label>
              <select
                id={`${id}-destination`}
                value={destination}
                onChange={(event) => setDestination(event.target.value)}
                disabled={busy}
                autoFocus
              >
                <option value="">Choose a thread</option>
                {targets.map((node) => (
                  <option key={node.id} value={node.id}>
                    {node.title}
                    {node.parentId
                      ? ` · ${nodes.find((parent) => parent.id === node.parentId)?.title ?? "Sub-thread"}`
                      : ""}
                  </option>
                ))}
              </select>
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
