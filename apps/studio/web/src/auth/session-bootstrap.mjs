const NON_SESSION_PATHS = new Set(["/agent-consent", "/git-device", "/build-runner"]);
const STANDALONE_HASH_PARAMS = ["document", "decision", "chatLink"];
const STANDALONE_AUTH_SEARCH_PARAMS = ["identityError", "authRequest", "mfa"];
const STANDALONE_LINK_HASH = /(?:^#|&)(?:invite|reset|join)=/;
const DESIGN_INDEX_HASH = /^#dev\/components(?:\?|$)/;

/** True when this location renders inside the workspace shell (sidebar + inset PageShell),
 * so auth loading paints the same inset frame and keeps the loading indicator in one place. */
export function usesWorkspaceLoadingShell(loc = typeof window !== "undefined" ? window.location : null) {
  if (!loc) return false;
  const pathname = String(loc.pathname || "/");
  if (NON_SESSION_PATHS.has(pathname)) return false;
  const hash = String(loc.hash || "");
  if (STANDALONE_LINK_HASH.test(hash) || hash === "#email" || DESIGN_INDEX_HASH.test(hash)) return false;
  const search = new URLSearchParams(String(loc.search || ""));
  if (STANDALONE_AUTH_SEARCH_PARAMS.some(key => search.has(key))) return false;
  const hashParams = new URLSearchParams(hash.startsWith("#") ? hash.slice(1) : hash);
  if (STANDALONE_HASH_PARAMS.some(key => hashParams.has(key))) return false;
  return true;
}

/** @type {Promise<Response> | null} */
let pendingBootstrap = null;

/** Structural deep equality for JSON-serializable session payloads. */
export function sessionsEqual(a, b) {
  if (Object.is(a, b)) return true;
  if (a === null || b === null || typeof a !== "object" || typeof b !== "object") return false;
  if (Array.isArray(a) || Array.isArray(b)) {
    if (!Array.isArray(a) || !Array.isArray(b) || a.length !== b.length) return false;
    for (let i = 0; i < a.length; i++) {
      if (!sessionsEqual(a[i], b[i])) return false;
    }
    return true;
  }
  const keysA = Object.keys(a);
  const keysB = Object.keys(b);
  if (keysA.length !== keysB.length) return false;
  for (const key of keysA) {
    if (!Object.prototype.hasOwnProperty.call(b, key)) return false;
    if (!sessionsEqual(a[key], b[key])) return false;
  }
  return true;
}

/** Keeps the previous session reference when a refresh returns structurally identical data. */
export function reconcileSession(previous, next) {
  return previous !== null && next !== null && sessionsEqual(previous, next) ? previous : next;
}

/** Starts `GET /auth/session` eagerly at module evaluation so it runs in parallel with React mount. */
export function startSessionBootstrap(fetchFn = globalThis.fetch, pathname = typeof window !== "undefined" ? window.location.pathname : "") {
  if (pendingBootstrap || typeof fetchFn !== "function") return pendingBootstrap;
  if (NON_SESSION_PATHS.has(pathname)) return null;
  let promise;
  try {
    promise = Promise.resolve(fetchFn("/auth/session", { credentials: "same-origin", cache: "no-store" }));
  } catch (cause) {
    promise = Promise.reject(cause);
  }
  // Prevent unhandled rejection if the page unmounts before AuthBoundary consumes it.
  promise.catch(() => {});
  pendingBootstrap = promise;
  return pendingBootstrap;
}

/** Consumes the in-flight eager bootstrap request once; subsequent refreshes issue a fresh fetch. */
export function consumeSessionBootstrap() {
  const promise = pendingBootstrap;
  pendingBootstrap = null;
  return promise;
}

/** Test helper to reset module state between runs. */
export function resetSessionBootstrap() {
  pendingBootstrap = null;
}
