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
  return <main className="standalone-preview prototype-running"><Preview thread={thread} /></main>;
}
