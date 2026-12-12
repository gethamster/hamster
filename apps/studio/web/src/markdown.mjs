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
 * Matches the Settings modal route grammar (`settings-route.ts`) and excludes legacy `#settings/releases`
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
