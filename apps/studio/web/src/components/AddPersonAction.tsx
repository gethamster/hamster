import { Plus } from "lucide-react";
import { PeoplePickerAction } from "./PeoplePickerAction";

type Member = { id: string };

/** Add person: a search over the organization's people that adds the chosen one to the thread.
 * It stays open, so several people can be added in turn. */
export function AddPersonAction({ members, orgId, onAdd, initiallyOpen = false, compact = false }: {
  members: Member[];
  orgId: string;
  onAdd: (userId: string) => boolean | Promise<boolean>;
  initiallyOpen?: boolean;
  compact?: boolean;
}) {
  return <PeoplePickerAction compact={compact} triggerLabel="Add person" trigger={<><Plus size={14} aria-hidden="true" />{!compact && "Add person"}</>}
    popupLabel="Add person to thread" searchLabel="Add teammates…" orgId={orgId}
    marked={members} markLabel="In thread" initiallyOpen={initiallyOpen}
    onPick={async userId => { await onAdd(userId); return false; }} />;
}
