/** What to call a titled file or record: its trimmed title, else its path, else `fallback`.
 * The server allows an empty (or blank) title, so every surface falls back the same way. */
export function displayTitle(record, fallback = "Untitled") {
  return record?.title?.trim() || record?.path?.trim() || fallback;
}
