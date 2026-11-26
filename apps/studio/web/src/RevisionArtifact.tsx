import { X } from "lucide-react";
import { useEffect, useState } from "react";
import { request } from "./api";
import { userMessage } from "./api-errors.mjs";
import { splitFrontmatter, titledBody } from "./markdown.mjs";
import { MarkdownView } from "./MarkdownView";
import { VersionDiff } from "./KnowledgeVersions";
import { PageContent } from "./components/PageContent";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { Button } from "@/components/ui/button";
import { revisionVersions } from "./thread-timeline.mjs";
import type { RevisionStep, RunEntry } from "./revision-runs.mjs";
import type { DocumentView } from "./knowledge-types";

const meta = "text-xs text-muted-foreground";

/**
 * One revision line opened in the thread's side panel: the version it shows, with the lines it
 * added and removed against the version before it. Read only, like a row of the version history;
 * "Current version" opens the document as it is now.
 */
export function RevisionArtifact({ projectId, entry, onOpenCurrent, onClose }: {
  projectId: string; entry: RunEntry; onOpenCurrent: (() => void) | null; onClose: () => void;
}) {
  // A run of revisions (`revisionRuns`) opens on its combined changes; each revision opens on its own.
  const steps = entry.revisions ?? [];
  const [stepId, setStepId] = useState<string | null>(null);
  const step = steps.find(item => item.entryId === stepId);
  const versions = step?.documentId && step.revision
    ? { documentId: step.documentId, revision: step.revision, previousDocumentId: step.previousDocumentId, previousRevision: step.previousRevision }
    : revisionVersions(entry);
  const [mode, setMode] = useState<"changes" | "text">("changes");
  const at = useVersion(projectId, versions?.documentId, versions?.revision);
  const before = useVersion(projectId, versions?.previousDocumentId, versions?.previousRevision);
  const body = (found?: string) => found ? splitFrontmatter(found).body : "";
  const title = entry.about?.title || "Proposal";
  const when = new Date(entry.at).toLocaleString();
  return <PageContent className="artifact-document" spacing="responsive">
    <div className="artifact-document-scroll grid content-start gap-3">
      <PanelContentHeader title={title} actions={<Button variant="ghost" size="icon-sm" aria-label="Close knowledge" onClick={onClose}><X size={16} /></Button>} />
      <p className={meta}>{entry.summary} · <time dateTime={entry.at}>{when}</time>{entry.data?.changed ? ` · ${entry.data.changed}` : ""}</p>
      {steps.length > 1 && <RunSteps entry={entry} steps={steps} selected={stepId} onSelect={setStepId} />}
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
        : <VersionDiff before={titledBody(before.data)} after={titledBody(at.data)} />}
    </div>
  </PageContent>;
}

/** The revisions a run covers: all of them together, or one at a time. */
function RunSteps({ entry, steps, selected, onSelect }: {
  entry: RunEntry; steps: RevisionStep[]; selected: string | null; onSelect: (id: string | null) => void;
}) {
  const choice = (id: string | null, label: string, detail: string | null, title?: string) => <li key={id ?? "all"}>
    <Button variant={selected === id ? "secondary" : "ghost"} size="sm" aria-pressed={selected === id} title={title}
      className="h-auto w-full justify-start gap-2 py-1 text-left whitespace-normal" onClick={() => onSelect(id)}>
      <span className="shrink-0 font-medium whitespace-nowrap">{label}</span>{detail && <span className={meta}>{detail}</span>}
    </Button>
  </li>;
  return <ul className="m-0 grid list-none gap-0.5 p-0" aria-label="Revisions">
    {choice(null, `All ${steps.length} revisions · v${entry.data?.from ?? 1} → v${entry.data?.to ?? steps.length + 1}`, null)}
    {steps.map(step => choice(step.entryId, `v${step.from ?? "?"} → v${step.to ?? "?"}`, step.changed, new Date(step.at).toLocaleString()))}
  </ul>;
}

type Read = { data?: string; error?: unknown };

/** One document's content at an exact published revision; nothing while either is unknown. */
function useVersion(projectId: string, documentId?: string | null, revision?: string | null): Read {
  const [read, setRead] = useState<Read>({});
  useEffect(() => {
    setRead({});
    if (!documentId || !revision) return;
    const controller = new AbortController();
    void request<DocumentView>(`/api/v1/projects/${encodeURIComponent(projectId)}/knowledge/documents/${encodeURIComponent(documentId)}?revision=${encodeURIComponent(revision)}`, { signal: controller.signal })
      .then(({ document }) => { if (!controller.signal.aborted) setRead({ data: document.content }); })
      .catch(error => { if (!controller.signal.aborted) setRead({ error }); });
    return () => controller.abort();
  }, [projectId, documentId, revision]);
  return read;
}
