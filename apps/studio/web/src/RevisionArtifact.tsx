import { useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { request } from "./api";
import { userMessage } from "./api-errors.mjs";
import { splitFrontmatter } from "./markdown.mjs";
import { MarkdownView } from "./MarkdownView";
import { VersionDiff } from "./KnowledgeVersions";
import { PageContent } from "./components/PageContent";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { Button } from "@/components/ui/button";
import { revisionVersions, type ConversationEntry } from "./thread-timeline.mjs";
import type { DocumentView } from "./knowledge-types";

const meta = "text-xs text-muted-foreground";

/**
 * One revision line opened in the thread's side panel: the version it shows, with the lines it
 * added and removed against the version before it. Read only, like a row of the version history;
 * "Current version" opens the document as it is now.
 */
export function RevisionArtifact({ projectId, entry, onOpenCurrent }: {
  projectId: string; entry: ConversationEntry; onOpenCurrent: (() => void) | null;
}) {
  const versions = revisionVersions(entry);
  const [mode, setMode] = useState<"changes" | "text">("changes");
  const read = (documentId?: string | null, revision?: string | null) => ({
    queryKey: ["knowledge-version", projectId, documentId, revision],
    queryFn: ({ signal }: { signal: AbortSignal }) => request<DocumentView>(
      `/api/v1/projects/${encodeURIComponent(projectId)}/knowledge/documents/${encodeURIComponent(documentId!)}?revision=${encodeURIComponent(revision!)}`, { signal }),
    enabled: !!documentId && !!revision, staleTime: Infinity,
  });
  const at = useQuery(read(versions?.documentId, versions?.revision));
  const before = useQuery(read(versions?.previousDocumentId, versions?.previousRevision));
  const body = (found?: DocumentView) => found ? splitFrontmatter(found.document.content).body : "";
  const title = entry.about?.title || "Proposal";
  const when = new Date(entry.at).toLocaleString();
  return <PageContent className="artifact-document" spacing="responsive">
    <div className="artifact-document-scroll grid gap-3">
      <PanelContentHeader title={title} />
      <p className={meta}>{entry.summary} · <time dateTime={entry.at}>{when}</time>{entry.data?.changed ? ` · ${entry.data.changed}` : ""}</p>
      <div className="flex flex-wrap items-center gap-1">
        <Button variant={mode === "changes" ? "secondary" : "ghost"} size="sm" aria-pressed={mode === "changes"} onClick={() => setMode("changes")}>Changes</Button>
        <Button variant={mode === "text" ? "secondary" : "ghost"} size="sm" aria-pressed={mode === "text"} onClick={() => setMode("text")}>Full text</Button>
        {onOpenCurrent && <Button variant="outline" size="sm" onClick={onOpenCurrent}>Current version</Button>}
      </div>
      {!versions ? <p className={meta}>This line does not say which versions it compares.</p>
        : at.error ? <p role="alert">{userMessage(at.error, "This version is unavailable. Try again.")}</p>
        : !at.data ? <p className={meta}>Loading…</p>
        : mode === "text" ? <MarkdownView content={body(at.data)} frontmatter={false} />
        : !versions.previousRevision ? <p className={meta}>The first version. Nothing to compare.</p>
        : before.error ? <p role="alert">{userMessage(before.error, "The earlier version is unavailable. Try again.")}</p>
        : !before.data ? <p className={meta}>Loading…</p>
        : <VersionDiff before={body(before.data)} after={body(at.data)} />}
    </div>
  </PageContent>;
}
