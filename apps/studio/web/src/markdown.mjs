// Minimal, dependency-free Markdown parsing for read-only OKF views.
// Output is plain data; the view renders text nodes only, so no HTML is injected.

/** @typedef {{kind:"text"|"code"|"strong"|"em",text:string}|{kind:"link",text:string,href:string}} Inline */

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

/** Only http(s), mailto and relative links are kept; anything else renders as text. */
export function safeHref(href) {
  const value = String(href || "").trim();
  if (/^(https?:|mailto:)/i.test(value)) return value;
  if (/^[a-z][a-z0-9+.-]*:/i.test(value) || value.startsWith("//")) return null;
  return value || null;
}

/** @returns {Inline[]} */
export function parseInline(text) {
  const out = [];
  // Code spans follow CommonMark: a run of N backticks closes only on a run of exactly N,
  // so `` `x` `` keeps its inner backticks. Underscores emphasise only at word edges, so
  // file names like IMG_2025_HDR.heic stay literal.
  const pattern = /((?<!`)(`+)(?!`)[\s\S]*?(?<!`)\2(?!`))|(\*\*[^*]+\*\*)|(\*[^*\s][^*]*\*|(?<![\p{L}\p{N}_])_[^_\s][^_]*_(?![\p{L}\p{N}_]))|(\[[^\]]+\]\([^)\s]+\))/gu;
  let last = 0;
  for (const match of text.matchAll(pattern)) {
    if (match.index > last) out.push({ kind: "text", text: text.slice(last, match.index) });
    const token = match[0];
    if (match[1]) out.push({ kind: "code", text: codeSpanText(token.slice(match[2].length, -match[2].length)) });
    else if (match[3]) out.push({ kind: "strong", text: token.slice(2, -2) });
    else if (match[4]) out.push({ kind: "em", text: token.slice(1, -1) });
    else {
      const link = /^\[([^\]]+)\]\(([^)\s]+)\)$/.exec(token);
      const href = link && safeHref(link[2]);
      out.push(href ? { kind: "link", text: link[1], href } : { kind: "text", text: token });
    }
    last = match.index + token.length;
  }
  if (last < text.length) out.push({ kind: "text", text: text.slice(last) });
  return out;
}

/** CommonMark: strip one space from each side when both are present and the span isn't all spaces. */
function codeSpanText(text) {
  return text.length > 2 && text.startsWith(" ") && text.endsWith(" ") && text.trim() ? text.slice(1, -1) : text;
}

export function markdownBlocks(body) {
  const lines = String(body ?? "").replace(/\r\n/g, "\n").split("\n");
  const blocks = [];
  let paragraph = [];
  const flush = () => {
    if (paragraph.length) blocks.push({ kind: "paragraph", inline: parseInline(paragraph.join(" ")) });
    paragraph = [];
  };
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    if (line.startsWith("```")) {
      flush();
      const code = [];
      while (++i < lines.length && !lines[i].startsWith("```")) code.push(lines[i]);
      blocks.push({ kind: "code", text: code.join("\n") });
      continue;
    }
    const heading = /^(#{1,6})\s+(.*)$/.exec(line);
    if (heading) { flush(); blocks.push({ kind: "heading", level: heading[1].length, inline: parseInline(heading[2]) }); continue; }
    if (/^\s*([-*_])(\s*\1){2,}\s*$/.test(line)) { flush(); blocks.push({ kind: "rule" }); continue; }
    const item = /^\s*([-*+]|\d+[.)])\s+(.*)$/.exec(line);
    if (item) {
      flush();
      const ordered = /\d/.test(item[1]);
      const items = [parseInline(item[2])];
      while (i + 1 < lines.length) {
        const next = /^\s*([-*+]|\d+[.)])\s+(.*)$/.exec(lines[i + 1]);
        if (!next || /\d/.test(next[1]) !== ordered) break;
        items.push(parseInline(next[2]));
        i++;
      }
      blocks.push({ kind: "list", ordered, items });
      continue;
    }
    if (line.startsWith(">")) { flush(); blocks.push({ kind: "quote", inline: parseInline(line.replace(/^>\s?/, "")) }); continue; }
    if (!line.trim()) { flush(); continue; }
    paragraph.push(line.trim());
  }
  flush();
  return blocks;
}

/** Parses Markdown for display. Files may open with YAML frontmatter; chat text never does,
 * so `frontmatter: false` keeps a leading `---` block as part of the body. `omitTitle` drops a
 * leading H1 that exactly repeats the title a surrounding header already shows. */
export function markdownDocument(content, { frontmatter = true, omitTitle } = {}) {
  const { meta, body } = frontmatter ? splitFrontmatter(content) : { meta: [], body: String(content ?? "") };
  const blocks = markdownBlocks(body);
  const [first] = blocks;
  const repeatsTitle = !!omitTitle?.trim() && first?.kind === "heading" && first.level === 1 &&
    first.inline.map((part) => part.text).join("").trim() === omitTitle.trim();
  return { meta, blocks: repeatsTitle ? blocks.slice(1) : blocks };
}
