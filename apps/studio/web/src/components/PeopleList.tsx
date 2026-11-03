import { DividedList } from "./DividedList";
import { initials } from "../initials.mjs";
import "./people-panel.css";

export function PeopleList({ people }: { people: { id: string; name: string; detail?: string }[] }) {
  return <DividedList className="people-directory-list">{people.map(person => <li key={person.id}>
    <span className="person-avatar" aria-hidden="true">{initials(person.name)}</span>
    <div className="person-details"><strong>{person.name}</strong>{person.detail && <span>{person.detail}</span>}</div>
  </li>)}</DividedList>;
}
