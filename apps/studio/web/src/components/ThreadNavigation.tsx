import { Popover } from "@base-ui/react/popover";
import { useId, useState } from "react";
import { ArrowLeft, Network, Send } from "lucide-react";
import { Button } from "@/components/ui/button";
import { handleListboxKey } from "./listbox-keys";
import { SearchInput } from "./SearchInput";
import { useActionFeedback } from "./ActionFeedback";
import "./thread-navigation.css";
import { overlayPositioning } from "./overlay";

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
  const [sending, setSending] = useState<string | null>(null);
  const [error, setError] = useState("");
  const [query, setQuery] = useState("");
  const [active, setActive] = useState(0);
  const listId = useId();
  const feedback = useActionFeedback();
  const targets = nodes.filter((node) => node.id !== currentId);
  const parentTitle = (node: ThreadNode) => node.parentId ? nodes.find((candidate) => candidate.id === node.parentId)?.title : undefined;
  // The targets are every conversation in the workspace, so the menu always filters (on title and parent).
  const search = query.trim().toLocaleLowerCase();
  const matches = search ? targets.filter((node) => `${node.title} ${parentTitle(node) ?? ""}`.toLocaleLowerCase().includes(search)) : targets;
  const activeIndex = Math.min(active, Math.max(matches.length - 1, 0));
  const message = text.trim();
  if (!targets.length || !message) return null;
  async function send(target: ThreadNode) {
    setSending(target.id);
    setError("");
    try {
      await onSend(target.id, message);
      setOpen(false);
      feedback(`Sent to “${target.title}”.`);
    } catch (caught) {
      setError(errorText(caught));
    } finally {
      setSending(null);
    }
  }
  return (
    <span className="thread-message-action">
      <Popover.Root
        open={open}
        onOpenChange={(next) => {
          if (sending) return;
          setOpen(next);
          setError("");
          setQuery("");
          setActive(0);
        }}
      >
        <Popover.Trigger
          render={<Button type="button" variant="ghost" size="icon-xs" />}
          aria-label="Send to thread"
          title="Send to thread"
        >
          <Send aria-hidden="true" />
        </Popover.Trigger>
        <Popover.Portal>
          <Popover.Positioner side="bottom" align="start" {...overlayPositioning} className="action-menu-positioner">
            <Popover.Popup className="overlay-surface action-menu thread-send-menu" aria-label="Send to thread">
              {error && <p className="action-menu-error" role="alert">{error}</p>}
              <SearchInput label="Search threads" placeholder="Search threads…" value={query}
                onChange={(value) => { setQuery(value); setActive(0); }}
                inputProps={{
                  role: "combobox",
                  "aria-expanded": true,
                  "aria-controls": listId,
                  "aria-autocomplete": "list",
                  "aria-activedescendant": matches.length ? `${listId}-${activeIndex}` : undefined,
                  onKeyDown: (event) => handleListboxKey(event, {
                    count: sending ? 0 : matches.length,
                    active: activeIndex,
                    onActive: setActive,
                    onChoose: (index) => void send(matches[index]),
                    onDismiss: () => setOpen(false),
                  }),
                }}
              />
              <div id={listId} role="listbox" aria-label="Threads" className="thread-send-list">
                {matches.map((node, index) => {
                  const parent = parentTitle(node);
                  const detail = sending === node.id ? "Sending…" : parent;
                  return (
                    <button
                      key={node.id}
                      id={`${listId}-${index}`}
                      type="button"
                      role="option"
                      aria-selected={index === activeIndex}
                      className="overlay-item"
                      title={parent ? `${node.title} · ${parent}` : node.title}
                      disabled={!!sending}
                      onMouseDown={(event) => event.preventDefault()}
                      onClick={() => void send(node)}
                    >
                      <Network size={16} aria-hidden="true" />
                      <span className="thread-send-title" dir="auto">{node.title}</span>
                      {detail && <span className="thread-send-detail">{detail}</span>}
                    </button>
                  );
                })}
                {!matches.length && <div role="option" aria-disabled="true" aria-selected={false} className="overlay-item">No matching threads.</div>}
              </div>
            </Popover.Popup>
          </Popover.Positioner>
        </Popover.Portal>
      </Popover.Root>
    </span>
  );
}
