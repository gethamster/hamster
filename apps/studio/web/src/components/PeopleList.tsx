import type { ReactNode } from "react";
import { Item, ItemActions, ItemContent, ItemDescription, ItemMedia, ItemTitle } from "@/components/ui/item";
import { DividedList } from "./DividedList";
import { PersonAvatar } from "./PersonAvatar";

/** People as rows: avatar, name, what they do here, and one action. */
export function PeopleList({ people }: { people: { id: string; name: string; detail?: string; action?: ReactNode }[] }) {
  return <DividedList className="people-directory-list">{people.map(person => <Item key={person.id} size="sm" role="listitem"
    render={<li />} className="rounded-none px-0 py-3">
    <ItemMedia><PersonAvatar name={person.name} /></ItemMedia>
    <ItemContent className="person-details min-w-0">
      <ItemTitle className="line-clamp-none wrap-anywhere">{person.name}</ItemTitle>
      {person.detail && <ItemDescription className="text-xs wrap-anywhere">{person.detail}</ItemDescription>}
    </ItemContent>
    {person.action && <ItemActions className="person-action">{person.action}</ItemActions>}
  </Item>)}</DividedList>;
}
