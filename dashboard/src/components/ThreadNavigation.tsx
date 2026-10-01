import { useEffect, useId, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { ArrowLeft, Network, Send, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import "./thread-navigation.css";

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
  onCreate,
}: {
  current: ThreadNode;
  nodes: ThreadNode[];
  onOpen: (id: string) => void;
  onCreate: (title: string, handoff: string) => Result;
}) {
  const [open, setOpen] = useState(false);
  const [creating, setCreating] = useState(false);
  const [title, setTitle] = useState("");
  const [handoff, setHandoff] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const root = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const id = useId();
  const children = nodes.filter((node) => node.parentId === current.id);
  useEffect(() => {
    setOpen(false);
    setCreating(false);
    setError("");
    setTitle("");
    setHandoff("");
  }, [current.id]);
  useEffect(() => {
    if (!open) return;
    const outside = (event: PointerEvent) => {
      if (!root.current?.contains(event.target as Node)) setOpen(false);
    };
    const escape = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        setOpen(false);
        trigger.current?.focus();
      }
    };
    document.addEventListener("pointerdown", outside);
    document.addEventListener("keydown", escape);
    return () => {
      document.removeEventListener("pointerdown", outside);
      document.removeEventListener("keydown", escape);
    };
  }, [open]);
  return (
    <div className="thread-navigation" ref={root}>
      <Button
        ref={trigger}
        type="button"
        variant="ghost"
        size="icon-sm"
        title="Sub-threads"
        aria-label="Sub-threads"
        aria-expanded={open}
        aria-controls={id}
        onClick={() => {
          if (!open && !children.length) setCreating(true);
          setOpen((value) => !value);
        }}
      >
        <Network aria-hidden="true" />
      </Button>
      {open && (
        <div
          id={id}
          className="thread-navigation-popover"
          role="region"
          aria-label="Sub-threads"
        >
          <div className="thread-navigation-children">
            {children.map((child) => (
              <button
                key={child.id}
                type="button"
                onClick={() => {
                  setOpen(false);
                  onOpen(child.id);
                }}
              >
                {child.title}
              </button>
            ))}
          </div>
          {creating ? (
            <form
              className="thread-navigation-form"
              onSubmit={async (event) => {
                event.preventDefault();
                if (!title.trim()) {
                  setError("Enter a thread title.");
                  return;
                }
                setBusy(true);
                setError("");
                try {
                  await onCreate(title.trim(), handoff.trim());
                  setOpen(false);
                  setCreating(false);
                  setTitle("");
                  setHandoff("");
                } catch (caught) {
                  setError(errorText(caught));
                } finally {
                  setBusy(false);
                }
              }}
            >
              <label htmlFor={`${id}-title`}>Title</label>
              <Input
                id={`${id}-title`}
                value={title}
                onChange={(event) => setTitle(event.target.value)}
                maxLength={200}
                autoFocus
                disabled={busy}
              />
              <label htmlFor={`${id}-handoff`}>
                Task or handoff <span>(optional)</span>
              </label>
              <textarea
                id={`${id}-handoff`}
                value={handoff}
                onChange={(event) => setHandoff(event.target.value)}
                rows={3}
                maxLength={10000}
                disabled={busy}
              />
              {error && (
                <div role="alert" className="thread-navigation-error">
                  {error}
                </div>
              )}
              <div className="thread-navigation-actions">
                <Button
                  type="button"
                  variant="ghost"
                  disabled={busy}
                  onClick={() => {
                    setCreating(false);
                    if (!children.length) setOpen(false);
                    setError("");
                  }}
                >
                  Cancel
                </Button>
                <Button type="submit" disabled={busy}>
                  {busy ? "Creating…" : "Create thread"}
                </Button>
              </div>
            </form>
          ) : (
            <Button
              type="button"
              variant="ghost"
              onClick={() => setCreating(true)}
            >
              New sub-thread
            </Button>
          )}
        </div>
      )}
    </div>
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
            <form
              onSubmit={async (event) => {
                event.preventDefault();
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
            >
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
              <label htmlFor={`${id}-message`}>Message</label>
              <textarea
                id={`${id}-message`}
                value={message}
                onChange={(event) => setMessage(event.target.value)}
                rows={6}
                maxLength={20000}
                disabled={busy}
              />
              {error && (
                <div role="alert" className="thread-navigation-error">
                  {error}
                </div>
              )}
              <div className="thread-navigation-actions">
                <Button
                  type="button"
                  variant="ghost"
                  disabled={busy}
                  onClick={close}
                >
                  Cancel
                </Button>
                <Button type="submit" disabled={busy || !targets.length}>
                  {busy ? "Sending…" : "Send"}
                </Button>
              </div>
            </form>
          </dialog>,
          document.body,
        )}
    </span>
  );
}
