import { X } from "lucide-react";
import { useEffect, useState } from "react";
import { request } from "./api";
import { userMessage } from "./api-errors.mjs";
import { splitFrontmatter, titledBody } from "./markdown.mjs";
import { MarkdownView } from "./MarkdownView";
import { VersionDiff } from "./KnowledgeVersions";
import { DocumentPaneToolbar } from "./components/DocumentPaneToolbar";
import { PageTabs } from "./components/PageTabs";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { Button } from "@/components/ui/button";
import { revisionVersions } from "./thread-timeline.mjs";
import type { RevisionStep, RunEntry } from "./revision-runs.mjs";
import type { DocumentView } from "./knowledge-types";
import { dateAndTime } from "./reader-dates.mjs";

const meta = "text-xs text-muted-foreground";

type Mode = "changes" | "text";

/**
 * One revision line opened in the thread's side panel: the version it shows, with the lines it
 * added and removed against the version before it. Read only, like a row of the version history;
 * "Current version" opens the document as it is now.
 */
export function RevisionArtifact({ projectId, entry, onOpenCurrent, onClose, loaded }: {
  projectId: string; entry: RunEntry; onOpenCurrent: (() => void) | null; onClose: () => void;
  /** Each version's content by revision, already loaded (a journey's artboard); nothing is fetched. */
  loaded?: Record<string, string>;
}) {
  // A run of revisions (`revisionRuns`) opens on its combined changes; each revision opens on its own.
  const steps = entry.revisions ?? [];
  const [stepId, setStepId] = useState<string | null>(null);
  const step = steps.find(item => item.entryId === stepId);
  const versions = step?.documentId && step.revision
    ? { documentId: step.documentId, revision: step.revision, previousDocumentId: step.previousDocumentId, previousRevision: step.previousRevision }
    : revisionVersions(entry);
  const [mode, setMode] = useState<Mode>("changes");
  const at = useVersion(projectId, versions?.documentId, versions?.revision, loaded);
  const before = useVersion(projectId, versions?.previousDocumentId, versions?.previousRevision, loaded);
  const body = (found?: string) => found ? splitFrontmatter(found).body : "";
  const title = entry.about?.title || "Proposal";
  const when = dateAndTime(entry.at);
  // The tabs and actions stay put, as a knowledge document's do; the title, summary and text scroll below them.
  return <section className="knowledge-document flex h-full min-h-0 w-full flex-col">
    <DocumentPaneToolbar title={<PageTabs<Mode> ariaLabel="Revision views" value={mode} onChange={setMode} items={[
      { value: "changes", label: "Changes" }, { value: "text", label: "Full text" },
    ]} />} actions={<>
      {onOpenCurrent && <Button variant="outline" size="sm" onClick={onOpenCurrent}>Current version</Button>}
      <Button variant="ghost" size="icon-sm" aria-label="Close knowledge" onClick={onClose}><X size={16} /></Button>
    </>} />
    <div className="knowledge-document-body relative -me-(--pane-content-inset) grid min-h-0 flex-1 content-start gap-3 overflow-y-auto overscroll-contain pe-(--pane-content-inset)">
      <div className="px-2"><PanelContentHeader title={title} /></div>
      <p className={`${meta} px-2`}>{entry.summary} · <time dateTime={entry.at}>{when}</time>{entry.data?.changed ? ` · ${entry.data.changed}` : ""}</p>
      {steps.length > 1 && <RunSteps entry={entry} steps={steps} selected={stepId} onSelect={setStepId} />}
      {!versions ? <p className={meta}>This line does not say which versions it compares.</p>
        : at.error ? <p role="alert">{userMessage(at.error, "This version is unavailable. Try again.")}</p>
        : !at.data ? <p className={meta}>Loading…</p>
        : mode === "text" ? <div className="px-2"><MarkdownView content={body(at.data)} frontmatter={false} /></div>
        : !versions.previousRevision ? <p className={meta}>The first version. Nothing to compare.</p>
        : before.error ? <p role="alert">{userMessage(before.error, "The earlier version is unavailable. Try again.")}</p>
        : !before.data ? <p className={meta}>Loading…</p>
        : <VersionDiff before={titledBody(before.data)} after={titledBody(at.data)} />}
    </div>
  </section>;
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
function useVersion(projectId: string, documentId?: string | null, revision?: string | null, loaded?: Record<string, string>): Read {
  const [read, setRead] = useState<Read>({});
  useEffect(() => {
    setRead({});
    if (!documentId || !revision || loaded) return;
    const controller = new AbortController();
    void request<DocumentView>(`/api/v1/projects/${encodeURIComponent(projectId)}/knowledge/documents/${encodeURIComponent(documentId)}?revision=${encodeURIComponent(revision)}`, { signal: controller.signal })
      .then(({ document }) => { if (!controller.signal.aborted) setRead({ data: document.content }); })
      .catch(error => { if (!controller.signal.aborted) setRead({ error }); });
    return () => controller.abort();
  }, [projectId, documentId, revision, loaded]);
  return loaded && revision ? { data: loaded[revision] } : read;
}
