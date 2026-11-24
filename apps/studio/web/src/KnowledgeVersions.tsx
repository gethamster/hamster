import { useEffect, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { ChevronDown, ChevronUp, Link2 } from "lucide-react";
import { request } from "./api";
import { userMessage } from "./api-errors.mjs";
import { knowledgeHash } from "./knowledge.mjs";
import { lineDiff } from "./line-diff.mjs";
import { splitFrontmatter } from "./markdown.mjs";
import { MarkdownView } from "./MarkdownView";
import { cn } from "cn";
import { Badge } from "./components/ui/badge";
import { Button } from "./components/ui/button";
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from "./components/ui/sheet";
import { toast } from "./components/ui/sonner";
import type { DocumentView, HistoryEntry } from "./knowledge-types";

/** Small muted text for loading and empty states. */
const meta = "text-xs text-muted-foreground";
const STATUS: Record<string, string> = { proposed: "Proposal", accepted: "Accepted", rejected: "Rejected", superseded: "Superseded", retired: "Retired" };

/** "v3" when the history holds every version, so a number never changes meaning; otherwise none. */
export function versionLabel(view: DocumentView, index: number) {
  return view.historyComplete ? `v${view.history.length - index}` : null;
}

/** The status a version had, with the reason of the decision that made it, from the receipts. */
function statusOf(view: DocumentView, entry: HistoryEntry) {
  const receipt = view.receipts.find(receipt => receipt.revision === entry.revision);
  return { label: STATUS[entry.status ?? ""] ?? "Reference", reason: receipt?.rationale || "", by: receipt?.actor };
}

/**
 * The document's versions, newest first, in a side sheet. Old versions are read only here:
 * nothing in the sheet decides, and "Copy link to this version" is the only version link.
 */
export function KnowledgeVersions({ view, projectId, open, onOpenChange, initial }: {
  view: DocumentView; projectId: string; open: boolean; onOpenChange: (open: boolean) => void; initial?: string | null;
}) {
  const history = view.history;
  const [selected, setSelected] = useState(() => Math.max(0, history.findIndex(entry => entry.revision === initial)));
  const [mode, setMode] = useState<"changes" | "text">("changes");
  useEffect(() => { if (open && initial) setSelected(Math.max(0, history.findIndex(entry => entry.revision === initial))); }, [open, initial, history]);
  const entry = history[selected];
  const previous = history[selected + 1];
  const read = (revision?: string) => ({
    queryKey: ["knowledge-version", projectId, view.document.id, revision],
    queryFn: ({ signal }: { signal: AbortSignal }) => request<DocumentView>(`/api/v1/projects/${projectId}/knowledge/documents/${view.document.id}?revision=${revision}`, { signal }),
    enabled: open && !!revision, staleTime: Infinity,
  });
  const at = useQuery(read(entry?.revision));
  const before = useQuery(read(previous?.revision));
  const body = (found?: DocumentView) => found ? splitFrontmatter(found.document.content).body : "";

  async function copyLink() {
    if (!entry) return;
    const url = `${window.location.origin}${window.location.pathname}#${knowledgeHash({ project: projectId, doc: view.document.id, version: entry.revision })}`;
    try { await navigator.clipboard.writeText(url); toast.success("Link to this version copied.", { id: "knowledge:version-link" }); }
    catch { toast.error("The link could not be copied.", { id: "knowledge:version-link" }); }
  }

  return <Sheet open={open} onOpenChange={onOpenChange}>
    <SheetContent side="right" className="knowledge-versions data-[side=right]:sm:max-w-3xl">
      <SheetHeader>
        <SheetTitle>Version history</SheetTitle>
        <SheetDescription>{history.length === 1 ? "1 version" : `${history.length} versions`}. Earlier versions are read only.</SheetDescription>
      </SheetHeader>
      <div className="grid min-h-0 flex-1 grid-cols-[minmax(12rem,16rem)_minmax(0,1fr)] gap-4 overflow-hidden px-4 pb-4 max-sm:grid-cols-1 max-sm:overflow-y-auto">
        <ol role="list" className="m-0 grid min-w-0 list-none content-start gap-1 overflow-y-auto p-0" aria-label="Versions">
          {history.map((item, index) => {
            const status = statusOf(view, item);
            return <li key={item.revision}>
              <button type="button" aria-current={index === selected ? "true" : undefined} onClick={() => setSelected(index)}
                className={cn("knowledge-version-row relative flex w-full min-w-0 flex-col items-start gap-0.5 rounded-md px-3 py-2.5 text-left transition-colors hover:bg-accent/60 focus-visible:outline-2 focus-visible:outline-ring",
                  index === selected && "bg-muted hover:bg-muted before:absolute before:inset-y-2 before:left-0 before:w-0.5 before:rounded-full before:bg-primary")}>
                <span className={cn("flex items-center gap-2 text-sm font-medium", index === selected ? "text-foreground" : "text-foreground/80")}>{versionLabel(view, index) ?? new Date(item.at).toLocaleDateString()}{index === 0 && <Badge variant="outline">Current</Badge>}</span>
                <span className="text-xs text-muted-foreground [overflow-wrap:anywhere]">{status.label}{status.reason ? ` · ${status.reason}` : ""}</span>
                <span className="text-xs text-muted-foreground">{item.actor} · <time dateTime={item.at}>{new Date(item.at).toLocaleString()}</time></span>
              </button>
            </li>;
          })}
        </ol>
        {entry && <section className="flex min-h-0 min-w-0 flex-col gap-3 overflow-y-auto" aria-label="Selected version">
          <div className="flex flex-wrap items-center gap-1">
            <Button variant="ghost" size="icon-sm" aria-label="Newer version" disabled={selected === 0} onClick={() => setSelected(selected - 1)}><ChevronUp size={16} /></Button>
            <Button variant="ghost" size="icon-sm" aria-label="Older version" disabled={selected >= history.length - 1} onClick={() => setSelected(selected + 1)}><ChevronDown size={16} /></Button>
            <Button variant={mode === "changes" ? "secondary" : "ghost"} size="sm" aria-pressed={mode === "changes"} onClick={() => setMode("changes")}>Changes</Button>
            <Button variant={mode === "text" ? "secondary" : "ghost"} size="sm" aria-pressed={mode === "text"} onClick={() => setMode("text")}>Full text</Button>
            <Button variant="outline" size="sm" onClick={() => void copyLink()}><Link2 size={16} />Copy link to this version</Button>
          </div>
          {at.error ? <p role="alert">{userMessage(at.error, "This version is unavailable. Try again.")}</p>
            : !at.data ? <p className={meta}>Loading…</p>
            : mode === "text" ? <MarkdownView content={body(at.data)} frontmatter={false} />
            : !previous ? <p className={meta}>The first version. Nothing to compare.</p>
            : before.error ? <p role="alert">{userMessage(before.error, "The earlier version is unavailable. Try again.")}</p>
            : !before.data ? <p className={meta}>Loading…</p>
            : <VersionDiff before={body(before.data)} after={body(at.data)} />}
        </section>}
      </div>
    </SheetContent>
  </Sheet>;
}

export function VersionDiff({ before, after }: { before: string; after: string }) {
  const lines = lineDiff(before, after);
  if (!lines.some(line => line.kind !== "same")) return <p className={meta}>The text did not change. Only the status changed.</p>;
  return <pre className="m-0 font-mono text-xs leading-normal whitespace-pre-wrap wrap-anywhere" aria-label="Changes from the previous version">{lines.map((line, index) =>
    <div key={index} className={cn("flex gap-2 rounded-xs px-2", line.kind === "add" && "bg-success/15", line.kind === "del" && "bg-destructive/15 line-through decoration-destructive/50")}><span aria-hidden="true">{line.kind === "add" ? "+" : line.kind === "del" ? "−" : " "}</span>
      {line.kind === "add" && <span className="sr-only">Added: </span>}{line.kind === "del" && <span className="sr-only">Removed: </span>}{line.text}</div>)}</pre>;
}
