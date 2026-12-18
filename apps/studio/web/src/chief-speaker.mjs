/**
 * Who sent a message in a shared Chief conversation, from Studio's record of each message's
 * sender (`said`, in the order sent), never from the message's own words. A message sent from a
 * chat thread reads `Name: their words`; the page shows it under its recorded sender with only
 * their words, and the viewer's own as "You". A message with no record, or words that name
 * someone other than its recorded sender, is shown as it is.
 * @typedef {{ text: string, speaker?: string | null, own?: boolean }} Said
 * @param {string} text
 * @param {readonly Said[]} said
 * @returns {{ speaker?: string, words: string }}
 */
export function spokenBy(text, said) {
  const record = [...said].reverse().find(entry => entry.text === text);
  if (!record) return { words: text };
  const name = record.speaker?.trim() || undefined;
  const prefix = name ? `${name}: ` : undefined;
  const words = prefix && text.startsWith(prefix) ? text.slice(prefix.length) : text;
  if (record.own) return { speaker: "You", words };
  return name ? { speaker: name, words } : { words: text };
}
