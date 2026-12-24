import { Popover } from "@base-ui/react/popover";
import { Plus } from "lucide-react";
import { useEffect, useId, useState, type ReactNode } from "react";
import { request } from "../api";
import { PersonAvatar } from "./PersonAvatar";
import { peopleToAdd } from "../people-picker.mjs";
import { Button } from "./ui/button";
import { StatusPill } from "./StatusPill";
import { SearchInput } from "./SearchInput";
import { handleListboxKey } from "./listbox-keys";
import { overlayPositioning } from "./overlay";
import "./action-menu.css";
import "./people-panel.css";
import { userMessage } from "../api-errors.mjs";

type DirectoryUser = { id: string; name?: string; email?: string | null };

/** A button that opens a search over the organization's people; picking one is the whole action.
 * People in `marked` are listed but disabled, with their mark ("In thread", "Asked"); people in
 * `exclude` (such as the viewer) are left out. */
export function PeoplePickerAction({ trigger, triggerLabel, triggerIcon, compact = false, popupLabel, searchLabel, orgId, marked, markLabel, exclude = [], onPick, hint, initiallyOpen = false, variant = "secondary" }: {
  trigger: ReactNode;
  triggerLabel?: string;
  /** The mark for an icon-only trigger; adding a person defaults to Plus. */
  triggerIcon?: ReactNode;
  compact?: boolean;
  popupLabel: string;
  searchLabel: string;
  orgId: string;
  marked: { id: string }[];
  markLabel: string;
  exclude?: string[];
  onPick: (userId: string, name: string) => boolean | void | Promise<boolean | void>;
  hint?: string;
  initiallyOpen?: boolean;
  variant?: "secondary" | "default" | "outline";
}) {
  const [open, setOpen] = useState(initiallyOpen);
  const [directory, setDirectory] = useState<DirectoryUser[] | null>(null);
  const [error, setError] = useState("");
  const [query, setQuery] = useState("");
  const [active, setActive] = useState(0);
  const [picking, setPicking] = useState<string | null>(null);
  const listId = useId();
  useEffect(() => {
    if (!open || !orgId) return;
    let disposed = false;
    request(`/api/v1/organizations/${orgId}/users`)
      .then(users => { if (!disposed) { setDirectory(Array.isArray(users) ? users : users.users || []); setError(""); } })
      .catch(cause => { if (!disposed) setError(userMessage(cause)); });
    return () => { disposed = true; };
  }, [open, orgId]);
  const people = directory ? peopleToAdd(directory.filter(user => !exclude.includes(user.id)), marked, query) : [];
  const pickable = people.filter(person => !person.added);
  const activeIndex = Math.min(active, Math.max(pickable.length - 1, 0));
  async function pick(userId: string, name: string) {
    // The closing menu fades out with the keyboard still in its search, where the next person is now first:
    // it takes no further choice.
    if (!open || picking) return;
    setPicking(userId);
    try { if (await onPick(userId, name) !== false) setOpen(false); } finally { setPicking(null); }
  }
  return (
    <div className="panel-add-action panel-add-action-compact flex justify-end">
      <Popover.Root open={open} onOpenChange={next => {
          if (picking) return;
          setOpen(next);
          setQuery("");
          setActive(0);
        }}>
          <Popover.Trigger render={<Button type="button" data-new-action size={compact ? "icon-sm" : "sm"} variant={compact ? "ghost" : variant}
            aria-label={triggerLabel} title={compact ? triggerLabel : undefined} className={compact ? "text-foreground disabled:opacity-100" : "disabled:opacity-100"} />}>
            {compact ? triggerIcon ?? <Plus aria-hidden="true" /> : trigger}
          </Popover.Trigger>
          <Popover.Portal>
            <Popover.Positioner side="bottom" align="end" {...overlayPositioning} className="action-menu-positioner">
              <Popover.Popup className="overlay-surface action-menu people-picker" aria-label={popupLabel}>
                {error && <p className="action-menu-error" role="alert">{error}</p>}
                <SearchInput autoFocus label={searchLabel} value={query}
                  onChange={value => { setQuery(value); setActive(0); }}
                  inputProps={{
                    role: "combobox",
                    "aria-expanded": true,
                    "aria-controls": listId,
                    "aria-autocomplete": "list",
                    "aria-activedescendant": pickable.length ? `${listId}-${activeIndex}` : undefined,
                    onKeyDown: event => handleListboxKey(event, {
                      count: picking ? 0 : pickable.length,
                      active: activeIndex,
                      // The list scrolls (a directory can be long); keep the keyboard's row in sight.
                      onActive: index => { setActive(index); document.getElementById(`${listId}-${index}`)?.scrollIntoView({ block: "nearest" }); },
                      onChoose: index => void pick(pickable[index].id, pickable[index].name),
                      onDismiss: () => setOpen(false),
                    }),
                  }}
                />
                {hint && <p className="px-2 text-xs text-muted-foreground">{hint}</p>}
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
                      disabled={person.added || !!picking}
                      onMouseDown={event => event.preventDefault()}
                      onClick={() => void pick(person.id, person.name)}
                    >
                      <PersonAvatar name={person.name} size="default" />
                      <span className="people-picker-person">
                        <span dir="auto">{person.name}</span>
                        {person.detail && <small dir="auto">{person.detail}</small>}
                      </span>
                      {person.added && <StatusPill>{markLabel}</StatusPill>}
                    </button>
                  ))}
                  {directory && !people.length && <div role="option" aria-disabled="true" aria-selected={false} className="overlay-item">No matching people.</div>}
                </div>
              </Popover.Popup>
            </Popover.Positioner>
          </Popover.Portal>
      </Popover.Root>
    </div>
  );
}
