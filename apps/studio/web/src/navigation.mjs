// @ts-check
import { knowledgeFilters, knowledgeHash, knowledgeRoute } from "./knowledge.mjs";
import { signalsHash, signalsRoute } from "./signals.mjs";
import { threadHash, threadRoute } from "./threads.mjs";

const UUID = /^[\da-f]{8}-[\da-f]{4}-[\da-f]{4}-[\da-f]{4}-[\da-f]{12}$/i;
const VALID_CHANGE_SEGMENT = /^(?:submission:[\da-f]{8}-[\da-f]{4}-[\da-f]{4}-[\da-f]{4}-[\da-f]{12}|[\da-f]{8}-[\da-f]{4}-[\da-f]{4}-[\da-f]{4}-[\da-f]{12}|thread:[\da-f]{8}-[\da-f]{4}-[\da-f]{4}-[\da-f]{4}-[\da-f]{12}(?::[\da-f]{8}-[\da-f]{4}-[\da-f]{4}-[\da-f]{4}-[\da-f]{12})?|github:[1-9]\d*:[1-9]\d*)$/i;
const SIGNAL_CONTEXT_FIELDS = ["start", "end", "scope", "environment", "span", "service", "aggregation", "attribute", "attribute_value", "group_by"];

/** True when the current pathname is Studio's main SPA shell (not a test harness HTML file or standalone OAuth page).
 * @param {string} [pathname] */
export function canUseCanonicalPaths(pathname = typeof window !== "undefined" ? window.location.pathname : "/") {
  const path = String(pathname || "/");
  return path === "/" || path.startsWith("/threads/") || path.startsWith("/projects/");
}

/** Root pathname to use for non-canonical hash routes: `"/"` in the main app, preserving `/tests/*.html` harnesses.
 * @param {{ pathname: string }} [loc] */
function rootPathname(loc = typeof window !== "undefined" ? window.location : { pathname: "/" }) {
  return canUseCanonicalPaths(loc.pathname) ? "/" : (loc.pathname || "/");
}

/** Percent-encodes a change ID for a URL path segment while keeping `:` readable (RFC 3986 pchar).
 * @param {string} changeId */
function encodeChangeSegment(changeId) {
  return encodeURIComponent(changeId).replaceAll("%3A", ":").replaceAll("%3a", ":");
}

/** Parses canonical Studio path URLs:
 * - `/threads/<uuid>[?doc=<uuid>]`
 * - `/projects/<uuid>/threads/<uuid>[?doc=<uuid>]`
 * - `/projects/<uuid>/changes/<changeId>[?file=...]`
 * - `/projects/<uuid>/knowledge/<docUuid>[?version=<uuid>&q=...&standing=...&type=...&system=true]`
 * - `/projects/<uuid>/incidents/<incidentUuid>[?...]`
 * @param {string} pathname
 * @param {string} [search]
 */
export function parseCanonicalPath(pathname, search = "") {
  const segments = String(pathname || "").split("/").filter(Boolean);
  const query = new URLSearchParams(String(search || "").replace(/^\?/, ""));

  if (segments.length === 2 && segments[0] === "threads" && UUID.test(segments[1])) {
    const rawDoc = query.get("doc");
    return {
      kind: /** @type {const} */ ("thread"),
      thread: segments[1],
      doc: rawDoc && UUID.test(rawDoc) ? rawDoc : null,
    };
  }

  if (segments.length === 4 && segments[0] === "projects" && UUID.test(segments[1])) {
    const project = segments[1];
    if (segments[2] === "threads" && UUID.test(segments[3])) {
      const rawDoc = query.get("doc");
      return {
        kind: /** @type {const} */ ("thread"),
        project,
        thread: segments[3],
        doc: rawDoc && UUID.test(rawDoc) ? rawDoc : null,
      };
    }
    if (segments[2] === "changes") {
      let decoded = segments[3];
      try { decoded = decodeURIComponent(segments[3]); } catch { return null; }
      if (!VALID_CHANGE_SEGMENT.test(decoded)) return null;
      const change = UUID.test(decoded) ? `submission:${decoded}` : decoded;
      return {
        kind: /** @type {const} */ ("change"),
        project,
        change,
        file: query.get("file") || null,
      };
    }
    if (segments[2] === "knowledge" && UUID.test(segments[3])) {
      const rawVersion = query.get("version");
      return {
        kind: /** @type {const} */ ("knowledge"),
        project,
        doc: segments[3],
        version: rawVersion && UUID.test(rawVersion) ? rawVersion : null,
        q: query.get("q") || "",
        standing: query.get("standing") || "",
        type: query.get("type") || "",
        system: query.get("system") === "true",
      };
    }
    if (segments[2] === "incidents" && UUID.test(segments[3])) {
      /** @type {Record<string, string>} */
      const context = {};
      for (const field of SIGNAL_CONTEXT_FIELDS) {
        const value = query.get(field);
        if (value) context[field] = value;
      }
      return {
        kind: /** @type {const} */ ("incident"),
        project,
        incident: segments[3],
        context,
      };
    }
  }

  return null;
}

/** Converts a location (pathname + search + hash) into the effective route hash consumed by route parsers.
 * Explicit non-empty `#hash` takes precedence (e.g. `#settings` overlay on top of a canonical path, or legacy hash links).
 * @param {{ pathname: string, search?: string, hash?: string }} [loc] */
export function effectiveHash(loc = typeof window !== "undefined" ? window.location : { pathname: "/", search: "", hash: "" }) {
  const hash = String(loc?.hash || "");
  if (hash && hash !== "#") return hash;
  const parsed = parseCanonicalPath(loc?.pathname || "/", loc?.search || "");
  if (!parsed) return "";
  if (parsed.kind === "thread") {
    return `#${threadHash({ thread: parsed.thread, doc: parsed.doc })}`;
  }
  if (parsed.kind === "change") {
    const query = new URLSearchParams();
    query.set("project", parsed.project);
    query.set("change", parsed.change);
    if (parsed.file) query.set("file", parsed.file);
    return `#releases?${query}`;
  }
  if (parsed.kind === "knowledge") {
    const params = new URLSearchParams();
    params.set("knowledge", "");
    params.set("project", parsed.project);
    params.set("doc", parsed.doc);
    if (parsed.version) params.set("version", parsed.version);
    if (parsed.q) params.set("q", parsed.q);
    if (parsed.standing) params.set("standing", parsed.standing);
    if (parsed.type) params.set("type", parsed.type);
    if (parsed.system) params.set("system", "true");
    return `#${params.toString().replace("knowledge=", "knowledge")}`;
  }
  if (parsed.kind === "incident") {
    return `#${signalsHash("incidents", parsed.incident, { ...parsed.context, project: parsed.project })}`;
  }
  return "";
}

/** Builds the URL for a thread (`/threads/<uuid>` when canonical paths apply, else `#thread=...`).
 * @param {{ thread: string, doc?: string | null }} route
 * @param {{ pathname: string }} [loc] */
export function threadUrl({ thread, doc = null }, loc = typeof window !== "undefined" ? window.location : { pathname: "/" }) {
  if (canUseCanonicalPaths(loc.pathname) && UUID.test(thread)) {
    const query = doc && UUID.test(doc) ? `?doc=${encodeURIComponent(doc)}` : "";
    return `/threads/${thread}${query}`;
  }
  return `${rootPathname(loc)}#${threadHash({ thread, doc })}`;
}

/** Builds the URL for a change (`/projects/<uuid>/changes/<id>` when canonical paths apply).
 * @param {{ project?: string | null, change?: string | null, file?: string | null }} route
 * @param {{ pathname: string }} [loc] */
export function changeUrl({ project, change, file = null }, loc = typeof window !== "undefined" ? window.location : { pathname: "/" }) {
  if (canUseCanonicalPaths(loc.pathname) && project && UUID.test(project) && change && VALID_CHANGE_SEGMENT.test(change)) {
    const query = file ? `?file=${encodeURIComponent(file)}` : "";
    return `/projects/${project}/changes/${encodeChangeSegment(change)}${query}`;
  }
  const query = new URLSearchParams();
  if (project) query.set("project", project);
  if (change) query.set("change", change);
  if (file) query.set("file", file);
  return `${rootPathname(loc)}#releases${query.size ? `?${query}` : ""}`;
}

/** Builds the URL for a Knowledge page or document (`/projects/<uuid>/knowledge/<doc>` when canonical).
 * @param {{ project?: string | null, doc?: string | null, version?: string | null, filters?: { query: string, standings: string[], types: string[], includeSystem: boolean } }} [route]
 * @param {{ pathname: string }} [loc] */
export function knowledgeUrl({ project, doc, version, filters } = {}, loc = typeof window !== "undefined" ? window.location : { pathname: "/" }) {
  if (canUseCanonicalPaths(loc.pathname) && project && UUID.test(project) && doc && UUID.test(doc)) {
    const query = new URLSearchParams();
    if (version && UUID.test(version)) query.set("version", version);
    if (filters?.query) query.set("q", filters.query);
    if (filters?.standings?.length) query.set("standing", [...new Set(filters.standings)].sort().join(","));
    if (filters?.types?.length) query.set("type", [...new Set(filters.types)].sort().join(","));
    if (filters?.includeSystem) query.set("system", "true");
    return `/projects/${project}/knowledge/${doc}${query.size ? `?${query}` : ""}`;
  }
  return `${rootPathname(loc)}#${knowledgeHash({ project, doc, version, filters })}`;
}

/** Builds the URL for a Signals page or incident (`/projects/<uuid>/incidents/<id>` for incidents when canonical).
 * @param {string} view
 * @param {string} [signal]
 * @param {Record<string, string | undefined>} [context]
 * @param {{ pathname: string }} [loc] */
export function signalsUrl(view, signal = "", context = {}, loc = typeof window !== "undefined" ? window.location : { pathname: "/" }) {
  const project = context?.project;
  if (view === "incidents" && canUseCanonicalPaths(loc.pathname) && project && UUID.test(project) && signal && UUID.test(signal)) {
    const query = new URLSearchParams();
    for (const field of SIGNAL_CONTEXT_FIELDS) {
      if (field === "project") continue;
      if (context[field]) query.set(field, context[field]);
    }
    return `/projects/${project}/incidents/${signal}${query.size ? `?${query}` : ""}`;
  }
  return `${rootPathname(loc)}#${signalsHash(view, signal, context)}`;
}

/** Builds a root-anchored hash URL (e.g. `/#releases`, `/#system`, `/`) so navigating away from a canonical path resets pathname to `/`.
 * @param {string} hash
 * @param {{ pathname: string }} [loc] */
export function hashUrl(hash, loc = typeof window !== "undefined" ? window.location : { pathname: "/" }) {
  const normalized = String(hash || "").replace(/^#/, "");
  return `${rootPathname(loc)}${normalized ? `#${normalized}` : ""}`;
}

/** Maps a legacy `#fragment` URL on `/` to its canonical path URL, or `null` when it has no canonical path form.
 * @param {{ pathname: string, search?: string, hash?: string }} [loc] */
export function canonicalUrlForLegacyHash(loc = typeof window !== "undefined" ? window.location : { pathname: "/", search: "", hash: "" }) {
  if (!canUseCanonicalPaths(loc.pathname)) return null;
  const hash = String(loc.hash || "");
  if (!hash || hash === "#") return null;

  // 1. #thread=<uuid>[&doc=<uuid>]
  const t = threadRoute(hash);
  if (t.thread && UUID.test(t.thread)) {
    return threadUrl({ thread: t.thread, doc: t.doc }, loc);
  }

  // 2. #releases?project=<uuid>&change=<id>[&file=...]
  if (hash.startsWith("#releases?")) {
    const query = new URLSearchParams(hash.slice("#releases?".length));
    const view = query.get("view");
    const project = query.get("project");
    const change = query.get("change");
    const imported = query.get("review") === "imported";
    if ((!view || view === "changes") && !imported && project && UUID.test(project) && change && VALID_CHANGE_SEGMENT.test(change)) {
      return changeUrl({ project, change, file: query.get("file") }, loc);
    }
  }

  // 3. #knowledge&project=<uuid>&doc=<uuid>[&...]
  const k = knowledgeRoute(hash);
  if (k.project && UUID.test(k.project) && k.doc && UUID.test(k.doc) && new URLSearchParams(hash.slice(1)).has("knowledge")) {
    return knowledgeUrl({ project: k.project, doc: k.doc, version: k.version, filters: knowledgeFilters(hash) }, loc);
  }

  // 4. #signals&view=incidents&signal=<uuid>&project=<uuid>[&...]
  if (new URLSearchParams(hash.slice(1)).has("signals")) {
    const s = signalsRoute(hash);
    if (s.view === "incidents" && s.project && UUID.test(s.project) && s.signal && UUID.test(s.signal)) {
      return signalsUrl("incidents", s.signal, s, loc);
    }
  }

  return null;
}

/** Normalizes a legacy `#fragment` URL (or `/projects/<uuid>/threads/<uuid>`) to its canonical path URL via `history.replaceState`, without adding a history entry. */
export function normalizeLegacyHashInPlace() {
  if (typeof window === "undefined") return false;
  let canonical = canonicalUrlForLegacyHash(window.location);
  if (!canonical && (!window.location.hash || window.location.hash === "#")) {
    const parsed = parseCanonicalPath(window.location.pathname, window.location.search);
    if (parsed?.kind === "thread" && "project" in parsed) {
      canonical = threadUrl({ thread: parsed.thread, doc: parsed.doc }, window.location);
    }
  }
  if (!canonical) return false;
  const current = `${window.location.pathname}${window.location.search}${window.location.hash}`;
  if (current === canonical) return false;
  window.history.replaceState(window.history.state, "", canonical);
  lastTrackedUrl = window.location.href;
  return true;
}

/** The `/#settings…` address for a typed or copied `/settings…` path, or `null` for any other path. Settings is a
 * hash route over the page beneath it, so `/settings` is never a page of its own. A hash already on the address wins.
 * The path's query belongs to the Settings page, except the sign-in parameters, which are read from the address's query.
 * @param {{ pathname: string, search?: string, hash?: string }} loc */
export function settingsPathUrl({ pathname, search = "", hash = "" }) {
  const path = /^\/(settings(?:\/.*)?)$/.exec(pathname)?.[1].replace(/\/+$/, "");
  if (!path) return null;
  if (hash && hash !== "#") return `/${search}${hash}`;
  const page = new URLSearchParams(search);
  const signIn = new URLSearchParams();
  for (const key of ["identityError", "mfa", "enroll", "sso"]) {
    const value = page.get(key);
    if (value !== null) signIn.set(key, value);
    page.delete(key);
  }
  return `/${signIn.size ? `?${signIn}` : ""}#${path}${page.size ? `?${page}` : ""}`;
}

// Runs as this module loads, before sign-in or any route parser reads the address.
if (typeof window !== "undefined") {
  const settings = settingsPathUrl(window.location);
  if (settings) window.history.replaceState(window.history.state, "", settings);
}

let lastTrackedUrl = typeof window !== "undefined" ? window.location.href : "";
/** @type {Set<(event: { oldURL: string, newURL: string }) => void>} */
const subscribers = new Set();
let windowListenersAttached = false;

/** Synchronizes the tracked URL after direct `history.pushState`/`replaceState` calls (e.g. `#settings` overlay). */
export function syncTrackedUrl() {
  if (typeof window !== "undefined") lastTrackedUrl = window.location.href;
}

/** @param {string} oldURL @param {string} newURL */
function dispatchToSubscribers(oldURL, newURL) {
  for (const listener of [...subscribers]) {
    listener({ oldURL, newURL });
  }
}

function ensureWindowListeners() {
  if (windowListenersAttached || typeof window === "undefined") return;
  windowListenersAttached = true;
  /** @param {HashChangeEvent} event */
  const onHash = (event) => {
    const newURL = window.location.href;
    // Deduplicate when `popstate` (including any in-place legacy hash normalization) already handled this transition.
    if (newURL === lastTrackedUrl) return;
    const oldURL = event.oldURL || lastTrackedUrl || newURL;
    lastTrackedUrl = newURL;
    dispatchToSubscribers(oldURL, newURL);
  };
  const onPop = () => {
    const newURL = window.location.href;
    if (newURL === lastTrackedUrl) return;
    const oldURL = lastTrackedUrl || newURL;
    lastTrackedUrl = newURL;
    dispatchToSubscribers(oldURL, newURL);
  };
  /** @param {Event} event */
  const onNav = (event) => {
    const detail = /** @type {CustomEvent<{ oldURL: string, newURL: string }>} */ (event).detail;
    const newURL = detail?.newURL || window.location.href;
    const oldURL = detail?.oldURL || lastTrackedUrl || newURL;
    lastTrackedUrl = newURL;
    dispatchToSubscribers(oldURL, newURL);
  };
  window.addEventListener("hashchange", onHash);
  window.addEventListener("popstate", onPop);
  window.addEventListener("studio-navigate", onNav);
}

/** Navigates to `url` using the History API and notifies all subscribers via `studio-navigate`.
 * @param {string} url
 * @param {{ replace?: boolean }} [options] */
export function navigate(url, { replace = false } = {}) {
  if (typeof window === "undefined") return;
  const oldURL = window.location.href;
  const target = new URL(url, window.location.origin);
  if (target.href === oldURL) return;
  const next = `${target.pathname}${target.search}${target.hash}`;
  if (replace) window.history.replaceState(null, "", next);
  else window.history.pushState(null, "", next);
  const newURL = window.location.href;
  lastTrackedUrl = newURL;
  window.dispatchEvent(new CustomEvent("studio-navigate", { detail: { oldURL, newURL } }));
}

/** Returns the current relative route URL (`pathname + search + hash`) for remembering section state. */
export function currentRouteUrl() {
  if (typeof window === "undefined") return "/";
  return `${window.location.pathname}${window.location.search}${window.location.hash}`;
}

/** Subscribes to all SPA route changes (`hashchange`, `popstate`, and programmatic `navigate`).
 * Uses a single shared window dispatcher so every subscriber receives the exact same `(oldURL, newURL)`
 * and hash-only Back/Forward transitions fire once instead of twice.
 * @param {(event: { oldURL: string, newURL: string }) => void} listener */
export function subscribeNavigation(listener) {
  if (typeof window === "undefined") return () => {};
  ensureWindowListeners();
  subscribers.add(listener);
  return () => {
    subscribers.delete(listener);
  };
}
