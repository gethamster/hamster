import { lifecycleFor } from "./lifecycle.mjs";
import { Preview } from "./Preview";
import { decode } from "./workflow.mjs";
import { storageKey } from "./storage.mjs";
import "./prototype-panel.css";

export function StandalonePreview() {
  const id = new URLSearchParams(window.location.search).get("preview");
  let thread;
  try {
    thread = decode(localStorage.getItem(storageKey) || "")?.find((item: { id: string }) => item.id === id);
  } catch { /* Show recovery link when browser storage is unavailable. */ }
  if (!thread || !thread.revision) return <main className="standalone-preview-unavailable">
    <p>Preview unavailable.</p><a href="/">Open Foundry</a>
  </main>;
  const lifecycle = lifecycleFor(thread);
  const requested = new URLSearchParams(window.location.search).get("version") || lifecycle.currentVersionId;
  const version = lifecycle.versions.find((v: any) => v.id === requested);
  if (!version || version.id !== lifecycle.currentVersionId || version.preview.status !== "ready") return <main className="standalone-preview-unavailable"><p>Preview unavailable for this version.</p><a href={`/#thread=${encodeURIComponent(thread.id)}`}>Open thread</a></main>;
  return <main className="standalone-preview prototype-running"><Preview thread={thread} /></main>;
}
