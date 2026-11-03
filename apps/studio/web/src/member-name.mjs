/** A person's name from the thread members. Someone no longer listed (they left, or the
 * server sent only current members) reads as a generic label, never a raw id. Pass a
 * lowercase `fallback` where the name sits mid-sentence. */
export function memberName(members, id, fallback = "An authorized teammate") {
  return members?.find((member) => member.id === id)?.name || fallback;
}
