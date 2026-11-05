import { Popover } from "@base-ui/react/popover";
import { useEffect, useId, useState } from "react";
import { ArrowLeft, Ellipsis, Network, Send } from "lucide-react";
import { Button } from "@/components/ui/button";
import { handleListboxKey } from "./listbox-keys";
import { SearchInput } from "./SearchInput";
import { useActionFeedback } from "./ActionFeedback";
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
                    <Button size="icon-sm" variant="ghost" aria-label={`Manage ${child.title}`} aria-expanded={managing === child.id} onClick={() => setManaging(managing === child.id ? null : child.id)}><Ellipsis size={14} /></Button>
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
