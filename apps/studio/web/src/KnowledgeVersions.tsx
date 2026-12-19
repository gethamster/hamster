import { useEffect, useMemo, useRef, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { Link2 } from "lucide-react";
import { VersionRepair } from "./KnowledgeMaintenance";
import { apiSession, request } from "./api";
import { userMessage } from "./api-errors.mjs";
import { statusLabel } from "./knowledge.mjs";
import { knowledgeUrl } from "./navigation.mjs";
import { lineDiff } from "./line-diff.mjs";
import { splitFrontmatter } from "./markdown.mjs";
import { MarkdownView } from "./MarkdownView";
import { useVirtualWindow } from "./hooks/useVirtualWindow";
import { cn } from "cn";
import { Badge } from "./components/ui/badge";
import { Button } from "./components/ui/button";
import { LoadingPulse } from "./components/LoadingPulse";
import { Empty, EmptyDescription } from "./components/ui/empty";
import { toast } from "./components/ui/sonner";
import type { DocumentView, HistoryEntry } from "./knowledge-types";


/** "v3" when the history holds every version, so a number never changes meaning; otherwise none. */
export function versionLabel(view: DocumentView, index: number) {
  return view.historyComplete ? `v${view.history.length - index}` : null;
}

/** The status a version had, with the reason of the decision that made it, from the receipts. */
function statusOf(view: DocumentView, entry: HistoryEntry) {
  const receipt = view.receipts.find(receipt => receipt.revision === entry.revision);
  return { label: statusLabel(entry.status), reason: receipt?.rationale || "", by: receipt?.actor };
}

/** Read-only versions inside the document pane, with the selected text or its changes below the list. */
export function KnowledgeVersions({ view, projectId, initial, uses }: {
  uses?: (revision: string) => React.ReactNode;
  view: DocumentView; projectId: string; initial?: string | null;
}) {
  const history = view.history;
  const [selected, setSelected] = useState(() => Math.max(0, history.findIndex(entry => entry.revision === initial)));
  const [showChanges, setShowChanges] = useState(false);
  useEffect(() => { setShowChanges(false); }, [selected, initial]);
  useEffect(() => { if (initial) setSelected(Math.max(0, history.findIndex(entry => entry.revision === initial))); }, [initial, history]);
  const selectedIndex = Math.min(selected, Math.max(0, history.length - 1));
  const entry = history[selectedIndex];
  const previous = history[selectedIndex + 1];
  const read = (revision?: string) => ({
    queryKey: ["knowledge-version", projectId, view.document.id, revision],
    queryFn: ({ signal }: { signal: AbortSignal }) => request<DocumentView>(`/api/v1/projects/${projectId}/knowledge/documents/${view.document.id}?revision=${revision}`, { signal }),
    enabled: !!revision, staleTime: Infinity,
  });
  const at = useQuery(read(entry?.revision));
  const before = useQuery(read(previous?.revision));
  const body = (found?: DocumentView) => found ? splitFrontmatter(found.document.content).body : "";
  // The title is compared too, so a title fix shows as a change.
  const titled = (found?: DocumentView) => found ? `# ${found.document.title ?? ""}\n\n${body(found)}` : "";
  const comparable = !!at.data && !!before.data && titled(at.data) !== titled(before.data);

  async function copyLink() {
    if (!entry) return;
    const url = `${window.location.origin}${knowledgeUrl({ project: projectId, doc: view.document.id, version: entry.revision })}`;
    try { await navigator.clipboard.writeText(url); toast.success("Link to this version copied.", { id: "knowledge:version-link" }); }
    catch { toast.error("The link could not be copied.", { id: "knowledge:version-link" }); }
  }

  if (!history.length) return <Empty className="min-h-full"><EmptyDescription className="text-base">No versions yet.</EmptyDescription></Empty>;
  return <div className="knowledge-versions min-w-0">
        {initial && !history.some(item=>item.revision===initial) &&
          <p role="status" className="mb-3 text-sm">The linked revision is missing from this history. Check the version you select.</p>}
        <ol role="list" className="m-0 mb-4 max-h-60 min-w-0 list-none divide-y overflow-y-auto border-b p-0" aria-label="Versions">
          {history.map((item, index) => {
            const status = statusOf(view, item);
            return <li key={item.revision} className="flex items-start gap-1">
              <button type="button" aria-current={index === selectedIndex ? "true" : undefined} onClick={() => setSelected(index)}
                className={cn("knowledge-version-row flex w-full min-w-0 flex-col gap-1 rounded-md px-2 py-2 text-left transition-colors hover:bg-hover-solid focus-visible:outline-2 focus-visible:outline-ring",
                  index === selectedIndex && "bg-surface-selected")}>
                <span className="flex min-w-0 items-center gap-2 text-sm font-medium">
                  {versionLabel(view, index) ?? new Date(item.at).toLocaleDateString()}
                  {index === 0 && <Badge variant="outline">Current</Badge>}
                  {status.label !== "Reference" && <span className="ml-auto text-xs font-normal text-muted-foreground">{status.label}</span>}
                </span>
                <span className="flex min-w-0 flex-wrap items-center justify-between gap-x-3 gap-y-1 text-xs text-muted-foreground">
                  <span className="wrap-anywhere">{item.maintenance ? "Knowledge dreaming" : item.actor}</span>
                  <time dateTime={item.at}>{new Date(item.at).toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" })}</time>
                </span>
                {item.reason && <span className="text-xs wrap-anywhere">{item.reason}</span>}
                {status.reason && <span className="text-xs text-muted-foreground wrap-anywhere">{status.reason}</span>}
              </button>
              <span className="w-8 shrink-0 pt-2">{index === selectedIndex && <Button variant="ghost" size="icon-sm" aria-label="Copy link to this version" title="Copy link to this version" onClick={() => void copyLink()}><Link2 size={16} /></Button>}</span>
            </li>;
          })}
        </ol>
        {entry && <section className="flex min-w-0 flex-col gap-3 px-2" aria-label="Selected version">
          {entry.maintenance && apiSession()?.projects.some(p => p.id === projectId && p.canManageAccess) &&
            <VersionRepair key={entry.revision} project={projectId} document={view.document.id} revision={entry.revision} />}
          {comparable && <div><Button variant="ghost" size="sm" aria-pressed={showChanges} onClick={() => setShowChanges(value => !value)}>{showChanges ? "Show document" : "Compare with previous"}</Button></div>}
          {at.error ? <p role="alert">{userMessage(at.error, "This version is unavailable. Try again.")}</p>
            : !at.data ? <LoadingPulse label="Loading version…" />
            : showChanges && comparable ? <VersionDiff before={titled(before.data)} after={titled(at.data)} />
            : <MarkdownView content={body(at.data)} frontmatter={false} />}
          {at.data && !at.error && !showChanges && uses?.(entry.revision)}
        </section>}
  </div>;
}

const DIFF_VIRTUAL_THRESHOLD = 300;
const DIFF_LINE_HEIGHT = 18;

export function VersionDiff({ before, after }: { before: string; after: string }) {
  const lines = useMemo(() => lineDiff(before, after), [before, after]);
  const hasChanges = useMemo(() => lines.some(line => line.kind !== "same"), [lines]);
  const containerRef = useRef<HTMLPreElement | null>(null);
  const resetKeyRef = useRef(0);
  const prevLinesRef = useRef(lines);
  if (prevLinesRef.current !== lines) {
    prevLinesRef.current = lines;
    resetKeyRef.current += 1;
  }
  const diffWindow = useVirtualWindow({
    count: lines.length,
    threshold: DIFF_VIRTUAL_THRESHOLD,
    estimateRowHeight: DIFF_LINE_HEIGHT,
    overscan: 30,
    containerRef,
    resetKey: resetKeyRef.current,
  });

  if (!hasChanges) return null;

  const visibleLines = diffWindow.virtualized ? lines.slice(diffWindow.start, diffWindow.end) : lines;
  return <pre ref={containerRef} className="m-0 font-mono text-xs leading-normal whitespace-pre-wrap wrap-anywhere" aria-label="Changes from the previous version">
    {diffWindow.virtualized && diffWindow.topPad > 0 && <div aria-hidden="true" style={{ height: diffWindow.topPad }} />}
    {visibleLines.map((line, offset) => {
      const index = diffWindow.virtualized ? diffWindow.start + offset : offset;
      return <div key={index} data-virtual-index={diffWindow.virtualized ? index : undefined} className={cn("flex gap-2 rounded-xs px-2", line.kind === "add" && "bg-success/15", line.kind === "del" && "bg-destructive/15 line-through decoration-destructive/50")}><span aria-hidden="true">{line.kind === "add" ? "+" : line.kind === "del" ? "−" : " "}</span>
        {line.kind === "add" && <span className="sr-only">Added: </span>}{line.kind === "del" && <span className="sr-only">Removed: </span>}{line.text}</div>;
    })}
    {diffWindow.virtualized && diffWindow.bottomPad > 0 && <div aria-hidden="true" style={{ height: diffWindow.bottomPad }} />}
  </pre>;
}
