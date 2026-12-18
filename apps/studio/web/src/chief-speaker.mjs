/**
 * A message a chat app sent into a shared Chief conversation reads `Name: their words`. The page
 * shows it under the person's name with only their words: `speakers` are the names the
 * conversation's messages may start with (its starter and everyone who sent one), and a message
 * from `ownName` reads as "You". Text that starts with no such name is shown as it is.
 * @param {string} text
 * @param {readonly string[]} speakers
 * @param {string | undefined} ownName
 * @returns {{ speaker?: string, words: string }}
 */
export function spokenBy(text, speakers, ownName) {
  const longestFirst = [...speakers].filter(name => name.trim()).sort((a, b) => b.length - a.length);
  for (const name of longestFirst) {
    const prefix = `${name}: `;
    if (text.startsWith(prefix)) return { speaker: name === ownName ? "You" : name, words: text.slice(prefix.length) };
  }
  return { words: text };
}
