/** Locate an @ query immediately before the caret, including multiword names. */
export function mentionQuery(text, cursor) {
  const before = text.slice(0, cursor);
  const match = before.match(/(?:^|\s)@([^@\n]{0,80})$/u);
  if (!match) return null;
  const start = before.lastIndexOf("@");
  const tail = text.slice(cursor).match(/^[\p{L}\p{N}_-]*/u)[0];
  return {
    start,
    end: cursor + tail.length,
    query: text.slice(start + 1, cursor),
  };
}
export function matchingMembers(members, query) {
  // Names may carry stray spaces ("  Sam   Lee "); match what a person would type.
  return members.filter((member) =>
    member.name.trim().replace(/\s+/g, " ").toLocaleLowerCase().startsWith(query.toLocaleLowerCase()),
  );
}
export function insertMention(text, query, name) {
  const prefix = text.slice(0, query.start) + "@" + name;
  const suffix = text.slice(query.end);
  const separator = /^[\s.,!?;:)\]}]/u.test(suffix) ? "" : " ";
  return {
    text: prefix + separator + suffix,
    cursor: prefix.length + (suffix.startsWith(" ") ? 1 : separator.length),
  };
}
/** Return plain React-safe text segments; never generate markup from names. */
export function mentionSegments(text, members) {
  const names = members
    .map((member) => member.name)
    .sort((a, b) => b.length - a.length);
  const parts = [];
  let plainStart = 0;
  for (let index = 0; index < text.length; index++) {
    if (text[index] !== "@" || (index > 0 && !/\s/u.test(text[index - 1])))
      continue;
    const name = names.find(
      (name) =>
        text.slice(index + 1, index + 1 + name.length).toLocaleLowerCase() ===
          name.toLocaleLowerCase() &&
        !/[\p{L}\p{N}_]/u.test(text[index + 1 + name.length] || ""),
    );
    if (!name) continue;
    if (index > plainStart)
      parts.push({ text: text.slice(plainStart, index), mention: false });
    const end = index + name.length + 1;
    parts.push({ text: text.slice(index, end), mention: true });
    plainStart = end;
    index = end - 1;
  }
  if (plainStart < text.length)
    parts.push({ text: text.slice(plainStart), mention: false });
  return parts;
}
