import { Popover } from "@base-ui/react/popover";
import { Plus } from "lucide-react";
import { useEffect, useId, useState } from "react";
import { request } from "../api";
import { initials } from "../initials.mjs";
import { peopleToAdd } from "../people-picker.mjs";
import { Button } from "./ui/button";
import { PeopleList } from "./PeopleList";
import { PanelContentHeader } from "./PanelContentHeader";
import { StatusPill } from "./StatusPill";
import { SearchInput } from "./SearchInput";
import { handleListboxKey } from "./listbox-keys";
import { overlayPositioning } from "./overlay";
import "./compact-controls.css";
import "./panel-add-action.css";
import "./action-menu.css";
import "./people-panel.css";

type Member = { id: string; name: string; role: string };
type DirectoryUser = { id: string; name?: string; email?: string | null };
export function PeoplePanel({
  members,
  orgId,
  secondApprover,
  onAdd,
  initiallyAdding = false,
}: {
  members: Member[];
  orgId: string;
  secondApprover: string;
  onAdd: (userId: string) => boolean | Promise<boolean>;
  initiallyAdding?: boolean;
}) {
  const [open, setOpen] = useState(initiallyAdding);
  const [directory, setDirectory] = useState<DirectoryUser[] | null>(null);
  const [error, setError] = useState("");
  const [query, setQuery] = useState("");
  const [active, setActive] = useState(0);
  const [adding, setAdding] = useState<string | null>(null);
  const listId = useId();
  useEffect(() => {
    if (!open || !orgId) return;
    let disposed = false;
    request(`/api/v1/organizations/${orgId}/users`)
      .then(users => { if (!disposed) { setDirectory(Array.isArray(users) ? users : users.users || []); setError(""); } })
      .catch(cause => { if (!disposed) setError((cause as Error).message); });
    return () => { disposed = true; };
  }, [open, orgId]);
  // v1 thread-invite-dropdown.tsx:602: people already in the thread stay listed, disabled and marked "In thread".
  const people = directory ? peopleToAdd(directory, members, query) : [];
  const addable = people.filter(person => !person.added);
  const activeIndex = Math.min(active, Math.max(addable.length - 1, 0));
  async function add(userId: string) {
    if (adding) return;
    setAdding(userId);
    try { await onAdd(userId); } finally { setAdding(null); }
  }
  return (
    <section className="people-directory" aria-label="Thread participants">
      <PanelContentHeader title="People" actions={
        <div className="panel-add-action compact-controls">
          <Popover.Root open={open} onOpenChange={next => {
            if (adding) return;
            setOpen(next);
            setQuery("");
            setActive(0);
          }}>
            <Popover.Trigger render={<Button type="button" size="sm" variant="secondary" />}>
              <Plus size={14} aria-hidden="true" />Add person
            </Popover.Trigger>
            <Popover.Portal>
              <Popover.Positioner side="bottom" align="end" {...overlayPositioning} className="action-menu-positioner">
                <Popover.Popup className="overlay-surface action-menu people-picker" aria-label="Add person to thread">
                  {error && <p className="action-menu-error" role="alert">{error}</p>}
                  <SearchInput label="Add teammates…" placeholder="Add teammates…" value={query}
                    onChange={value => { setQuery(value); setActive(0); }}
                    inputProps={{
                      role: "combobox",
                      "aria-expanded": true,
                      "aria-controls": listId,
                      "aria-autocomplete": "list",
                      "aria-activedescendant": addable.length ? `${listId}-${activeIndex}` : undefined,
                      onKeyDown: event => handleListboxKey(event, {
                        count: adding ? 0 : addable.length,
                        active: activeIndex,
                        // The list scrolls (a directory can be long); keep the keyboard's row in sight.
                        onActive: index => { setActive(index); document.getElementById(`${listId}-${index}`)?.scrollIntoView({ block: "nearest" }); },
                        onChoose: index => void add(addable[index].id),
                        onDismiss: () => setOpen(false),
                      }),
                    }}
                  />
                  <div id={listId} role="listbox" aria-label="People" className="people-picker-list" aria-busy={!directory && !error}>
                    {people.map((person, index) => (
                      <button
                        key={person.id}
                        id={person.added ? undefined : `${listId}-${index}`}
                        type="button"
                        role="option"
                        aria-selected={!person.added && index === activeIndex}
                        aria-disabled={person.added || undefined}
                        className="overlay-item"
                        disabled={person.added || !!adding}
                        onMouseDown={event => event.preventDefault()}
                        onClick={() => void add(person.id)}
                      >
                        <span className="person-avatar" aria-hidden="true">{initials(person.name)}</span>
                        <span className="people-picker-person">
                          <span dir="auto">{person.name}</span>
                          {person.detail && <small dir="auto">{person.detail}</small>}
                        </span>
                        {person.added && <StatusPill>In thread</StatusPill>}
                      </button>
                    ))}
                    {directory && !people.length && <div role="option" aria-disabled="true" aria-selected={false} className="overlay-item">No matching people.</div>}
                  </div>
                </Popover.Popup>
              </Popover.Positioner>
            </Popover.Portal>
          </Popover.Root>
        </div>
      } />
      <PeopleList people={members.map(member => ({ id: member.id, name: member.name,
        detail: `${member.role === "owner" ? "Thread owner" : member.role === "reviewer" ? "Release reviewer" : "Participant"}${secondApprover === member.id ? " · Second approver" : ""}` }))} />
    </section>
  );
}
