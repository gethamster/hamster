import { Component, type ReactNode } from "react";
import { Button } from "@/components/ui/button";
import { Empty, EmptyContent, EmptyDescription, EmptyHeader, EmptyTitle } from "./ui/empty";
import { isChunkLoadError, reloadOnceForChunkError } from "../chunk-reload.mjs";
import { errorDigest, sendOnboardingEvent } from "../onboarding-beacon";

/** Catches what a page throws while it renders, so the app never goes blank. A lazy chunk
 * that failed to load (a tab from before a release) reloads the page once; any other error,
 * or a chunk failure right after that reload, shows a message with a Reload button. */
export class PageErrorBoundary extends Component<{ children: ReactNode }, { error: unknown }> {
  state = { error: null as unknown };
  static getDerivedStateFromError(error: unknown) { return { error }; }
  componentDidCatch(error: unknown) {
    console.error("Studio page error", error);
    // React does not pass an error a boundary caught to window "error", so report it here as the beacon would.
    const label = error instanceof Error ? `${error.name}:${error.message}` : "render_error";
    sendOnboardingEvent("client_error", { digest: errorDigest(label) });
    // The message below stays up while the page reloads, in case the reload is cancelled.
    if (isChunkLoadError(error)) reloadOnceForChunkError();
  }
  render() {
    if (!this.state.error) return this.props.children;
    const updated = isChunkLoadError(this.state.error);
    return (
      <main className="flex min-h-svh items-center justify-center p-6">
        <Empty role="alert">
          <EmptyHeader>
            <EmptyTitle>This page did not load</EmptyTitle>
            <EmptyDescription>
              {updated
                ? "Hamster was updated while this page was open. Reload the page to continue."
                : "Something went wrong while showing this page. Reload the page to try again."}
            </EmptyDescription>
          </EmptyHeader>
          <EmptyContent>
            <Button autoFocus onClick={() => window.location.reload()}>Reload</Button>
          </EmptyContent>
        </Empty>
      </main>
    );
  }
}
