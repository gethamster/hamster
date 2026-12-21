// @ts-check
import { effectiveHash } from "./navigation.mjs";
import { isKnowledgeHash } from "./knowledge.mjs";
import { isSignalsHash } from "./signals.mjs";
import { isSystemHash } from "./system-route.mjs";
import { threadRoute } from "./threads.mjs";

const RELEASES_HASH = /^#(?:releases(?:\?|$)|settings\/(?:releases$|projects\/[^/]+\/releases$))/;
const SETTINGS_HASH = /^#settings(?:\/(?:[\w-]+|projects\/[^/]+\/(?:source|delivery|knowledge|build|dependencies|variables|telemetry|access)(?:\?.*)?))?$/;
const DESIGN_INDEX_HASH = /^#dev\/components(?:\?|$)/;

/**
 * Resolves which lazy route chunk the initial browser location needs, so `main.tsx` can start
 * fetching it in parallel with `GET /auth/session` instead of waiting for `AuthBoundary` to resolve.
 * @param {{ pathname: string, search?: string, hash?: string } | null} [loc]
 * @returns {'thread-detail' | 'releases' | 'knowledge' | 'signals' | 'system' | 'settings' | 'shared-document' | 'decision-request' | 'email-confirmations' | 'chat-link' | 'mcp-apps-index' | null}
 */
export function resolveInitialRouteChunk(loc = typeof window !== "undefined" ? window.location : null) {
  if (!loc) return null;
  const pathname = String(loc.pathname || "/");
  if (pathname === "/agent-consent" || pathname === "/git-device" || pathname === "/build-runner") return null;

  const rawHash = String(loc.hash || "");
  if (rawHash === "#email") return "email-confirmations";
  if (DESIGN_INDEX_HASH.test(rawHash)) return "mcp-apps-index";
  const rawParams = new URLSearchParams(rawHash.startsWith("#") ? rawHash.slice(1) : rawHash);
  if (rawParams.get("chatLink")) return "chat-link";
  if (rawParams.get("decision") !== null) return "decision-request";
  if (rawParams.get("document") !== null) return "shared-document";

  const hash = effectiveHash(loc);
  if (!hash || hash === "#") return "system";
  if (RELEASES_HASH.test(hash)) return "releases";
  if (SETTINGS_HASH.test(hash)) return "settings";
  if (isSignalsHash(hash)) return "signals";
  if (isSystemHash(hash)) return "system";
  if (isKnowledgeHash(hash)) return "knowledge";
  if (threadRoute(hash).thread) return "thread-detail";
  return null;
}
