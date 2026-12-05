import type { CSSProperties } from "react";
import { LoadingPulse } from "./LoadingPulse";
import { PageContent } from "./PageContent";
import "./page-shell.css";
import "./workspace-navigation.css";
import { readSidebarCollapsed, sidebarWidth } from "../sidebar-state.mjs";

/** Inset workspace frame shown while auth or workspace routes boot, matching WorkspaceApp's
 * saved sidebar width and inset card surface so the loading indicator never jumps. */
export function WorkspaceLoadingShell({ label = "Loading…" }: { label?: string }) {
  const width = sidebarWidth(readSidebarCollapsed(() => window.localStorage));
  return (
    <div className="app-shell has-navigation" style={{ "--sidebar-width": `${width}px` } as CSSProperties}>
      <aside className="workspace-nav" aria-hidden="true" />
      <main className="page-shell">
        <PageContent fill><LoadingPulse label={label} /></PageContent>
      </main>
    </div>
  );
}

/** Inset card frame for standalone routes (shared documents, decisions, consent, git device)
 * so auth, lazy chunk, and data-fetch loading share one surface and center position. */
export function StandaloneLoadingShell({ label = "Loading…" }: { label?: string }) {
  return (
    <div className="app-shell">
      <main className="page-shell">
        <PageContent fill><LoadingPulse label={label} /></PageContent>
      </main>
    </div>
  );
}
