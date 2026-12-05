import { resolveInitialRouteChunk } from "./route-preload.mjs";

const LOADERS: Record<NonNullable<ReturnType<typeof resolveInitialRouteChunk>>, () => Promise<unknown>> = {
  "thread-detail": () => import("./ThreadDetail"),
  releases: () => import("./ManagedReleases"),
  knowledge: () => import("./KnowledgePage"),
  signals: () => import("./SignalsPage"),
  system: () => import("./SystemConversation"),
  settings: () => import("./SettingsPanel"),
  "shared-document": () => import("./SharedDocument"),
  "decision-request": () => import("./DecisionRequest"),
  "email-confirmations": () => import("./EmailConfirmations"),
  "chat-link": () => import("./ChatLink"),
  "mcp-apps-index": () => import("./McpAppsIndex"),
};

/** Kicks off the lazy route chunk import for the initial URL while `/auth/session` is in flight. */
export function preloadInitialRouteChunk(loc = typeof window !== "undefined" ? window.location : null) {
  const chunk = resolveInitialRouteChunk(loc);
  if (!chunk) return null;
  const pending = LOADERS[chunk]();
  // Swallow network errors here; React.lazy will surface them cleanly if the route actually mounts.
  pending.catch(() => {});
  return pending;
}
