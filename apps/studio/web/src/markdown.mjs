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

/** Code ticks and emphasis marks, for reading Markdown as plain text. An underscore inside a word (`NODE_ENV`) and a
 * lone tilde (`~40`) are the author's own characters. */
export const EMPHASIS_MARKS = /[`*]+|~{2,}|(?<![\p{L}\p{N}_])_+|_+(?![\p{L}\p{N}_])/gu;

/** Reads Markdown as plain text with `read`, and leaves what stands between code ticks as written, so `_id` keeps its
 * underscore. A tick with no partner before the next blank line opens no code, nor does one behind a backslash.
 * While `read` runs, a number between two U+E000 marks each code's place, and the place of a U+E000 the text already had. */
export function readOutsideCode(text, read) {
  const kept = [];
  const held = text.replace(/\\[^\uE000]|(`+)(?!`)((?:(?!\n\s*\n)[^])*?[^`])\1(?!`)|`+|\uE000/g,
    (match, ticks, inside) => ticks || match === "\uE000" ? `\uE000${kept.push(inside ?? match) - 1}\uE000` : match);
  return read(held).replace(/\uE000(\d+)\uE000/g, (_, index) => kept[index]);
}

/** A YAML scalar as its text: a single-quoted one doubles `'` to escape it, a double-quoted
 * one escapes with a backslash. Left as written when it cannot be read. */
export function unquote(value) {
  const v = value.trim();
  if (/^'.*'$/.test(v)) return v.slice(1, -1).replace(/''/g, "'");
  if (/^".*"$/.test(v)) {
    try { return JSON.parse(v); } catch { return v.slice(1, -1); }
  }
  return v;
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

const LEADING_H1 = /^\s*#[ \t]+(.+?)[ \t#]*(?:\n|$)/;
/** A document's body as its reading view shows it, under a header that already shows the title:
 * a leading H1 is dropped whether or not it matches the title (it is the title, as `heading`
 * says), and when the body still has an H1 every heading moves down a level, so the body's
 * headings start at H2. Text inside fenced code is left alone. */
export function documentBody(body) {
  const text = String(body ?? "");
  const match = LEADING_H1.exec(text);
  const heading = match ? match[1].trim() : null;
  const rest = match ? text.slice(match[0].length) : text;
  let fenced = false;
  const lines = rest.split("\n");
  const isFence = line => /^\s*(```|~~~)/.test(line);
  const hasH1 = lines.some(line => (isFence(line) ? (fenced = !fenced, false) : !fenced && /^#[ \t]/.test(line)));
  if (!hasH1) return { heading, body: rest };
  fenced = false;
  return { heading, body: lines.map(line => {
    if (isFence(line)) { fenced = !fenced; return line; }
    return !fenced && /^#{1,5}[ \t]/.test(line) ? `#${line}` : line;
  }).join("\n") };
}

/** The body with the frontmatter title as a first heading, so comparing two versions shows a title change. */
export function titledBody(content) {
  const { meta, body } = splitFrontmatter(content);
  const title = meta.find(([key]) => key === "title")?.[1];
  return title ? `# ${title}\n\n${body}` : body;
}

const STUDIO_MEDIA_PATH =
  /^(?:\/api\/v1\/media\/[^/]+(?:\/preview)?|\/api\/v1\/threads\/[^/]+\/screenshots\/[^/]+|\/m\/[^/]+\/[^/]+\/\d+\/[^/]+)$/;

/** Allows only relative same-origin Studio media paths in Markdown images; blocks external URLs,
 * protocol-relative URLs, non-http schemes (data:, blob:, javascript:), and path traversal. */
export function safeMarkdownImageSrc(src) {
  if (typeof src !== "string") return null;
  const raw = src.trim();
  if (!raw || !raw.startsWith("/") || raw.startsWith("//") || raw.includes("\\") || /[\u0000-\u001f\u007f]/.test(raw)) {
    return null;
  }
  try {
    const url = new URL(raw, "https://studio.invalid");
    if (url.origin !== "https://studio.invalid" || url.protocol !== "https:") return null;
    if (!STUDIO_MEDIA_PATH.test(url.pathname)) return null;
    return `${url.pathname}${url.search}`;
  } catch {
    return null;
  }
}

const SETTINGS_PROJECT_HASH =
  /^#settings\/projects\/([^/]+)\/(source|delivery|knowledge|build|dependencies|variables|telemetry|access)(?:\?.*)?$/;
const SETTINGS_PAGE_HASH = /^#settings(?:\/([\w-]+))?(?:\?.*)?$/;

function isSettingsModalHash(hash) {
  const project = SETTINGS_PROJECT_HASH.exec(hash);
  if (project) {
    try { return decodeURIComponent(project[1]).length > 0; } catch { return false; }
  }
  const page = SETTINGS_PAGE_HASH.exec(hash);
  return Boolean(page && page[1] !== "releases");
}

/** Returns the `#settings` hash when `href` is a same-origin Studio Settings modal link
 * (e.g. `https://<origin>/#settings/agents` or `/#settings/agents`), or `null` otherwise.
 * Bare `#fragment` links return `null` so GFM footnotes and in-document anchors stay in place.
 * Matches the Settings modal route grammar (`settings-route.ts`) and excludes legacy Releases settings
 * routes (which navigate the workspace to Releases instead of opening the modal). */
export function sameOriginSettingsHash(href, currentLocation = typeof window !== "undefined" ? window.location : null) {
  if (typeof href !== "string" || !currentLocation?.origin) return null;
  const raw = href.trim();
  if (!raw || raw.startsWith("#")) return null;
  let url;
  try {
    url = new URL(raw, currentLocation.href || `${currentLocation.origin}${currentLocation.pathname || "/"}`);
  } catch {
    return null;
  }
  if (url.origin !== currentLocation.origin) return null;
  const currentPathname = currentLocation.pathname || "/";
  if (url.pathname !== "/" && url.pathname !== currentPathname) return null;
  if (url.search !== "") return null;
  if (!isSettingsModalHash(url.hash)) return null;
  return url.hash;
}

const SETTINGS_LINK_ROUTES = [
  // Inference + sub-tabs (longest-match-first)
  [String.raw`Instance(?:[ \t]*(?:→|->|>)[ \t]*|[ \t]+)Inference[ \t]*(?:→|->|>)[ \t]*Models`, "#settings/instance-inference?tab=models"],
  [String.raw`Instance(?:[ \t]*(?:→|->|>)[ \t]*|[ \t]+)Inference[ \t]*(?:→|->|>)[ \t]*Connections`, "#settings/instance-inference?tab=connections"],
  [String.raw`Instance(?:[ \t]*(?:→|->|>)[ \t]*|[ \t]+)Inference`, "#settings/instance-inference"],
  [String.raw`Personal(?:[ \t]*(?:→|->|>)[ \t]*|[ \t]+)Inference[ \t]*(?:→|->|>)[ \t]*Models`, "#settings/personal-inference?tab=models"],
  [String.raw`Personal(?:[ \t]*(?:→|->|>)[ \t]*|[ \t]+)Inference[ \t]*(?:→|->|>)[ \t]*Connections`, "#settings/personal-inference?tab=connections"],
  [String.raw`Personal(?:[ \t]*(?:→|->|>)[ \t]*|[ \t]+)Inference`, "#settings/personal-inference"],
  // Personal
  [String.raw`Personal[ \t]*(?:→|->|>)[ \t]*Profile`, "#settings/profile"],
  [String.raw`Personal[ \t]*(?:→|->|>)[ \t]*Appearance`, "#settings/appearance"],
  [String.raw`Personal[ \t]*(?:→|->|>)[ \t]*Security`, "#settings/security"],
  [String.raw`Personal[ \t]*(?:→|->|>)[ \t]*Agents[ \t]*(?:→|->|>)[ \t]*Webhook`, "#settings/agents"],
  [String.raw`Personal[ \t]*(?:→|->|>)[ \t]*Agents`, "#settings/agents"],
  [String.raw`Personal[ \t]*(?:→|->|>)[ \t]*Source`, "#settings/personal-source"],
  [String.raw`Agents[ \t]*(?:→|->|>)[ \t]*Webhook`, "#settings/agents"],
  [String.raw`Agents`, "#settings/agents"],
  // Organization
  [String.raw`Organization[ \t]*(?:→|->|>)[ \t]*Agents`, "#settings/organization-agents"],
  [String.raw`Organization[ \t]*(?:→|->|>)[ \t]*Source`, "#settings/organization-source"],
  [String.raw`Organization[ \t]*(?:→|->|>)[ \t]*People`, "#settings/people"],
  [String.raw`Organization[ \t]*(?:→|->|>)[ \t]*Sign-in`, "#settings/sign-in"],
  [String.raw`Organization[ \t]*(?:→|->|>)[ \t]*Business[ \t]+units`, "#settings/units"],
  [String.raw`Organization[ \t]*(?:→|->|>)[ \t]*Projects`, "#settings/projects"],
  [String.raw`Organization[ \t]*(?:→|->|>)[ \t]*Groups`, "#settings/groups"],
  [String.raw`Organization[ \t]*(?:→|->|>)[ \t]*Roles`, "#settings/roles"],
  [String.raw`Organization[ \t]*(?:→|->|>)[ \t]*Activity`, "#settings/activity"],
  [String.raw`Organization[ \t]*(?:→|->|>)[ \t]*Usage`, "#settings/usage"],
  // Instance
  [String.raw`Instance[ \t]*(?:→|->|>)[ \t]*Alerts`, "#settings/alerts"],
  [String.raw`Instance[ \t]*(?:→|->|>)[ \t]*Networks`, "#settings/networks"],
  [String.raw`Instance[ \t]*(?:→|->|>)[ \t]*Web[ \t]+search`, "#settings/web-search"],
  [String.raw`Instance[ \t]*(?:→|->|>)[ \t]*Source`, "#settings/instance-source"],
  [String.raw`Instance[ \t]*(?:→|->|>)[ \t]*Build`, "#settings/build-providers"],
  [String.raw`Instance[ \t]*(?:→|->|>)[ \t]*Updates`, "#settings/updates"],
  [String.raw`Instance[ \t]*(?:→|->|>)[ \t]*Secrets`, "#settings/secrets"],
];

const SETTINGS_PATH_RE = new RegExp(
  SETTINGS_LINK_ROUTES.map(([tail]) => `(\\bSettings[ \\t]*(?:→|->|>)[ \\t]*${tail}\\b)`).join("|"),
  "gi",
);

function parseFenceOpen(line) {
  const match = /^ {0,3}(`{3,}|~{3,})(.*)$/.exec(line);
  if (!match) return null;
  const char = match[1][0];
  if (char === "`" && match[2].includes("`")) return null;
  return { char, len: match[1].length };
}

function isFenceClose(line, fence) {
  const match = /^ {0,3}(`{3,}|~{3,})[ \t]*$/.exec(line);
  return Boolean(match && match[1][0] === fence.char && match[1].length >= fence.len);
}

function findInlineCodeEnd(text, start) {
  let ticks = 0;
  while (start + ticks < text.length && text[start + ticks] === "`") ticks += 1;
  let i = start + ticks;
  while (i < text.length) {
    if (text[i] === "`") {
      let run = 0;
      while (i + run < text.length && text[i + run] === "`") run += 1;
      if (run === ticks) return i + run;
      i += run;
    } else {
      i += 1;
    }
  }
  return -1;
}

function findMarkdownLinkEnd(text, start) {
  let i = start + 1;
  let depth = 1;
  while (i < text.length && depth > 0) {
    const ch = text[i];
    if (ch === "\\" && i + 1 < text.length) {
      i += 2;
    } else if (ch === "`") {
      const end = findInlineCodeEnd(text, i);
      if (end >= 0) {
        i = end;
      } else {
        while (i < text.length && text[i] === "`") i += 1;
      }
    } else if (ch === "[") {
      depth += 1;
      i += 1;
    } else if (ch === "]") {
      depth -= 1;
      i += 1;
    } else {
      i += 1;
    }
  }
  if (depth !== 0 || i >= text.length) return -1;
  if (text[i] === "(") {
    let j = i + 1;
    let parens = 1;
    while (j < text.length && parens > 0) {
      const ch = text[j];
      if (ch === "\\" && j + 1 < text.length) {
        j += 2;
      } else if (ch === "(") {
        parens += 1;
        j += 1;
      } else if (ch === ")") {
        parens -= 1;
        j += 1;
      } else if (ch === "\n" && text[j + 1] === "\n") {
        return -1;
      } else {
        j += 1;
      }
    }
    return parens === 0 ? j : -1;
  }
  if (text[i] === "[") {
    let j = i + 1;
    while (j < text.length) {
      const ch = text[j];
      if (ch === "\\" && j + 1 < text.length) {
        j += 2;
      } else if (ch === "[" || ch === "\n") {
        return -1;
      } else if (ch === "]") {
        return j + 1;
      } else {
        j += 1;
      }
    }
    return -1;
  }
  return -1;
}

function findAutolinkEnd(text, start) {
  const close = text.indexOf(">", start + 1);
  if (close < 0) return -1;
  const inner = text.slice(start + 1, close);
  if (!inner || /[\s<]/.test(inner)) return -1;
  const lower = inner.toLowerCase();
  if (lower.startsWith("http://") || lower.startsWith("https://") || lower.startsWith("mailto:")) {
    return close + 1;
  }
  return -1;
}

/** Plain `text` in parts: each canonical `Settings → ...` path it names with the `href` of its
 * page, and the words around them. For a line that is shown as written, not as Markdown. */
export function settingsParts(text) {
  const plain = String(text ?? "");
  const parts = [];
  let last = 0;
  for (const match of plain.matchAll(SETTINGS_PATH_RE)) {
    const route = SETTINGS_LINK_ROUTES.find((_, index) => match[index + 1] !== undefined);
    if (!route) continue;
    if (match.index > last) parts.push({ text: plain.slice(last, match.index) });
    parts.push({ text: match[0], href: route[1] });
    last = match.index + match[0].length;
  }
  if (last < plain.length) parts.push({ text: plain.slice(last) });
  return parts;
}

function linkifyPlainSettings(plain) {
  return settingsParts(plain).map((part) => part.href ? `[${part.text}](/${part.href})` : part.text).join("");
}

function linkifyInlineMarkdown(chunk) {
  let out = "";
  let i = 0;
  let plainStart = 0;
  while (i < chunk.length) {
    const ch = chunk[i];
    if (ch === "`") {
      const end = findInlineCodeEnd(chunk, i);
      if (end >= 0) {
        out += linkifyPlainSettings(chunk.slice(plainStart, i));
        out += chunk.slice(i, end);
        i = end;
        plainStart = end;
      } else {
        while (i < chunk.length && chunk[i] === "`") i += 1;
      }
    } else if (ch === "[") {
      const end = findMarkdownLinkEnd(chunk, i);
      if (end >= 0) {
        out += linkifyPlainSettings(chunk.slice(plainStart, i));
        out += chunk.slice(i, end);
        i = end;
        plainStart = end;
      } else {
        i += 1;
      }
    } else if (ch === "<") {
      const end = findAutolinkEnd(chunk, i);
      if (end >= 0) {
        out += linkifyPlainSettings(chunk.slice(plainStart, i));
        out += chunk.slice(i, end);
        i = end;
        plainStart = end;
      } else {
        i += 1;
      }
    } else {
      i += 1;
    }
  }
  out += linkifyPlainSettings(chunk.slice(plainStart));
  return out;
}

/** Deterministically hyperlinks bare canonical `Settings → ...` breadcrumb paths in Markdown prose
 * to relative `/#settings/...` links (handled in-place by `sameOriginSettingsHash`), skipping fenced
 * code blocks, inline code spans, existing Markdown links, and autolinks. Project-scoped paths
 * (`Settings → Project → ...`) are intentionally left untouched. */
export function linkifySettingsPaths(markdown) {
  const text = String(markdown ?? "");
  if (!text) return text;
  let out = "";
  let fence = null;
  let plainBuf = "";
  const lines = text.match(/[^\n]*\n|[^\n]+/g) ?? [];
  for (const line of lines) {
    const stripped = line.replace(/\r?\n$/, "");
    if (fence) {
      out += line;
      if (isFenceClose(stripped, fence)) fence = null;
    } else {
      const opened = parseFenceOpen(stripped);
      if (opened) {
        if (plainBuf) {
          out += linkifyInlineMarkdown(plainBuf);
          plainBuf = "";
        }
        out += line;
        fence = opened;
      } else {
        plainBuf += line;
      }
    }
  }
  if (plainBuf) out += linkifyInlineMarkdown(plainBuf);
  return out;
}

/** `text` with each Markdown link `[label](http(s)://…)` replaced by its label, for views that show
 * text plainly (a title, a list row). Studio stores team questions with such links. */
export function markdownLinkLabels(text) {
  return String(text ?? "").replace(/\[([^\[\]\n]{1,200})\]\((https?:\/\/[^\s()<>]+)\)/g, "$1");
}
