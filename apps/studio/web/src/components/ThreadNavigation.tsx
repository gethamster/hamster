import { Popover } from "@base-ui/react/popover";
import { useId, useState } from "react";
import { Send } from "lucide-react";
import { Button } from "@/components/ui/button";
import { handleListboxKey } from "./listbox-keys";
import { SearchInput } from "./SearchInput";
import "./thread-navigation.css";
import { BackButton } from "./BackButton";
import { overlayPositioning } from "./overlay";
import { useThreadAction } from "../thread-action";

type ThreadNode = { id: string; title: string; parentId: string | null };
type Result = void | Promise<void>;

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
  return <BackButton label={`Back to ${parent.title}`} onClick={() => onOpen(parent.id)} flush={flush} />;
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
  const [query, setQuery] = useState("");
  const [active, setActive] = useState(0);
  const listId = useId();
  const runThreadAction = useThreadAction();
  const targets = nodes.filter((node) => node.id !== currentId);
  const parentTitle = (node: ThreadNode) => node.parentId ? nodes.find((candidate) => candidate.id === node.parentId)?.title : undefined;
  // The targets are every conversation in the workspace, so the menu always filters (on title and parent).
  const search = query.trim().toLocaleLowerCase();
  const matches = search ? targets.filter((node) => `${node.title} ${parentTitle(node) ?? ""}`.toLocaleLowerCase().includes(search)) : targets;
  const activeIndex = Math.min(active, Math.max(matches.length - 1, 0));
  const message = text.trim();
  if (!targets.length || !message) return null;
  // A failure toasts under `thread:forward`, which a good forward dismisses; the menu stays open to try another thread.
  // An outcome not known closes it, so it cannot cover the line under the header; no read of this thread can show
  // whether the message reached the other one, so that line stays until the next forward, leaving, or Dismiss.
  async function send(target: ThreadNode) {
    // The closing menu fades out with the keyboard still in its search: it takes no further choice.
    if (!open || sending) return;
    setSending(target.id);
    const outcome = await runThreadAction(async () => onSend(target.id, message), {
      toastId: "thread:forward", settledBy: "nothing",
      success: { id: "thread:forwarded", message: () => `Sent to “${target.title}”.` },
    });
    setSending(null);
    if (outcome !== "failed") setOpen(false);
  }
  return (
    <span className="thread-message-action">
      <Popover.Root
        open={open}
        onOpenChange={(next) => {
          if (sending) return;
          setOpen(next);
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
              <SearchInput label="Search threads" value={query}
                onChange={(value) => { setQuery(value); setActive(0); document.getElementById(listId)?.scrollTo(0, 0); }}
                inputProps={{
                  role: "combobox",
                  "aria-expanded": true,
                  "aria-controls": listId,
                  "aria-autocomplete": "list",
                  "aria-activedescendant": matches.length ? `${listId}-${activeIndex}` : undefined,
                  onKeyDown: (event) => handleListboxKey(event, {
                    count: sending ? 0 : matches.length,
                    active: activeIndex,
                    onActive: (index) => { setActive(index); document.getElementById(`${listId}-${index}`)?.scrollIntoView({ block: "nearest" }); },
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
