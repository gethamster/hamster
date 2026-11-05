import { DividedList } from "./DividedList";
import { PersonAvatar } from "./PersonAvatar";
import "./people-panel.css";

export function PeopleList({ people }: { people: { id: string; name: string; detail?: string }[] }) {
  return <DividedList className="people-directory-list">{people.map(person => <li key={person.id}>
    <PersonAvatar name={person.name} />
    <div className="person-details"><strong>{person.name}</strong>{person.detail && <span>{person.detail}</span>}</div>
  </li>)}</DividedList>;
}
