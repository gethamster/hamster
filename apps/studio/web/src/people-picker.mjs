/** Directory people for the thread's "Add person" search, as v1's thread invite
 * dropdown lists them (studio packages/ai-chat/src/components/thread-invite-dropdown.tsx:399-409,
 * :602): a case-insensitive match on name or email, people already in the thread kept
 * but marked, so they can be shown disabled. Addable people come first so the
 * keyboard's active option always lands on someone who can be added. */
export function peopleToAdd(directory, members, query) {
  const needle = query.trim().replace(/\s+/g, " ").toLocaleLowerCase();
  const inThread = new Set(members.map((member) => member.id));
  const people = directory
    .map((user) => {
      const name = (user.name || "").trim().replace(/\s+/g, " ");
      const email = (user.email || "").trim();
      return { id: user.id, name: name || email || user.id, detail: name ? email : "", added: inThread.has(user.id) };
    })
    .filter((person) => !needle || `${person.name}\n${person.detail}`.toLocaleLowerCase().includes(needle));
  return [...people.filter((person) => !person.added), ...people.filter((person) => person.added)];
}
