// Frontmatter and title handling for read-only OKF views; MarkdownView renders the body.

/** Splits YAML frontmatter into displayable top-level key/value pairs. */
export function splitFrontmatter(content) {
  const text = String(content ?? "").replace(/\r\n/g, "\n");
  if (!text.startsWith("---\n")) return { meta: [], body: text };
  const end = text.indexOf("\n---", 4);
  if (end < 0) return { meta: [], body: text };
  const yaml = text.slice(4, end);
  const rest = text.slice(end + 4).replace(/^\n/, "");
  const meta = [];
  let parent = "";
  for (const line of yaml.split("\n")) {
    const top = /^([A-Za-z_][\w-]*):\s*(.*)$/.exec(line);
    const nested = /^\s{2}([A-Za-z_][\w-]*):\s*(.*)$/.exec(line);
    if (top) {
      parent = top[1];
      if (top[2]) meta.push([top[1], unquote(top[2])]);
    } else if (nested && parent && nested[2] && !nested[2].startsWith("-")) {
      meta.push([`${parent}.${nested[1]}`, unquote(nested[2])]);
    }
  }
  return { meta, body: rest };
}

function unquote(value) {
  const v = value.trim();
  return /^(['"]).*\1$/.test(v) ? v.slice(1, -1) : v;
}

/** Drops a leading H1, or a leading one-line paragraph, that exactly repeats `title` (the surrounding header already shows it),
 * unless it is the whole body. */
export function omitRepeatedTitle(body, title) {
  const wanted = String(title ?? "").trim();
  const match = /^\s*(?:#[ \t]+(.+?)[ \t#]*|([^\n]+?)[ \t]*(?=\n[ \t]*\n|\n?$))(?:\n|$)/.exec(body);
  const rest = match ? body.slice(match[0].length) : "";
  return wanted && rest.trim() && (match[1] ?? match[2]).trim() === wanted ? rest : body;
}

/** Splits content for display. Files may open with YAML frontmatter; chat text never does,
 * so `frontmatter: false` keeps a leading `---` block as part of the body. */
export function markdownDocument(content, { frontmatter = true, omitTitle } = {}) {
  const { meta, body } = frontmatter ? splitFrontmatter(content) : { meta: [], body: String(content ?? "") };
  const wanted = String(omitTitle ?? "").trim();
  return { meta: wanted ? meta.filter(([key, value]) => key !== "title" || value.trim() !== wanted) : meta, body: omitRepeatedTitle(body, omitTitle) };
}
