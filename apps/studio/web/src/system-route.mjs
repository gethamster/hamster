// @ts-check
// Hash routes for Chief: #system or #system&conversation=<id> (with optional &project=<projectId>).
const CONVERSATION_ID = /^[A-Za-z0-9_-]{1,128}$/;
const UUID = /^[\da-f]{8}-[\da-f]{4}-[\da-f]{4}-[\da-f]{4}-[\da-f]{12}$/i;

/** True when the hash targets Chief (`#system` or `#system&...`), not another page's `system=true` filter.
 * @param {string | null | undefined} hash */
export function isSystemHash(hash) {
  const raw = String(hash || "").replace(/^#/, "");
  return raw === "system" || raw.startsWith("system&");
}

/** Parses a Chief hash (`#system`, `#system&conversation=<id>`, optional `&project=<projectId>`).
 * @param {string | null | undefined} hash
 * @returns {{ conversation: string | null, project: string | null }} */
export function systemRoute(hash) {
  if (!isSystemHash(hash)) return { conversation: null, project: null };
  const params = new URLSearchParams(String(hash || "").replace(/^#/, ""));
  const rawConversation = params.get("conversation");
  const rawProject = params.get("project");
  return {
    conversation: rawConversation && CONVERSATION_ID.test(rawConversation) ? rawConversation : null,
    project: rawProject && UUID.test(rawProject) ? rawProject : null,
  };
}

/** Builds a Chief hash (`system` or `system&conversation=<id>`).
 * @param {{ conversation?: string | null, project?: string | null }} [route] */
export function systemHash({ conversation = null, project = null } = {}) {
  const params = new URLSearchParams();
  params.set("system", "");
  if (project && UUID.test(project)) params.set("project", project);
  if (conversation && CONVERSATION_ID.test(conversation)) params.set("conversation", conversation);
  return params.toString().replace("system=", "system");
}
