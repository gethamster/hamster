import { ThreadKnowledgeDocument } from "./ThreadKnowledgeDocument";
import { LifecyclePanel } from "./LifecyclePanel";
import { lifecycleFor, updateLifecycle } from "./lifecycle.mjs";
import { ListRow } from "./components/ListRow";
import { DividedList } from "./components/DividedList";
import { EmptyList } from "./components/EmptyList";
import { SubmitField } from "./components/SubmitField";
import { PageTabs } from "./components/PageTabs";
import { FileList } from "./components/FileList";
import { formatHistoryDate } from "./history-timeline.mjs";
import { PageContent } from "./components/PageContent";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { ReleaseLifecycle } from "./ReleaseLifecycle";
import { type ThreadCommand } from "./api";
import { MarkdownView } from "./MarkdownView";
import { PanelAddAction } from "./components/PanelAddAction";
import { useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { ArtifactReviewPill } from "./components/ArtifactReviewPill";
import { Button } from "@/components/ui/button";
import { FileText, Link2 } from "lucide-react";
import "./WorkPanels.css";
import {
  jobsFor,
} from "./jobs.mjs";
import { RevisionArtifact } from "./RevisionArtifact";
import { revisionEntryId } from "./thread-timeline.mjs";
import { revisionRuns } from "./revision-runs.mjs";
import type { ThreadDetail } from "./thread-shapes";
import { runAction } from "./run-action";
type Props = {
  thread: ThreadDetail;
  command: ThreadCommand;
  currentUserId: string;
};
function PlatformIcon({ url }: { url: string }) {
  const host = new URL(url).hostname;
  if (host === "github.com" || host.endsWith(".github.com"))
    return (
      <svg
        viewBox="0 0 24 24"
        width="20"
        height="20"
        aria-hidden="true"
        fill="currentColor"
      >
        <path d="M12 2a10 10 0 0 0-3.16 19.49c.5.09.68-.22.68-.48v-1.86c-2.78.6-3.37-1.18-3.37-1.18-.46-1.16-1.11-1.47-1.11-1.47-.91-.62.07-.61.07-.61 1 .07 1.53 1.03 1.53 1.03.89 1.53 2.34 1.09 2.91.83.09-.65.35-1.09.64-1.34-2.22-.25-4.55-1.11-4.55-4.94 0-1.09.39-1.98 1.03-2.68-.1-.25-.45-1.27.1-2.65 0 0 .84-.27 2.75 1.03A9.6 9.6 0 0 1 12 6.83c.85 0 1.71.12 2.51.34 1.91-1.3 2.75-1.03 2.75-1.03.55 1.38.2 2.4.1 2.65.64.7 1.03 1.59 1.03 2.68 0 3.84-2.34 4.69-4.57 4.94.36.31.68.92.68 1.85v2.75c0 .27.18.58.69.48A10 10 0 0 0 12 2Z" />
      </svg>
    );
  if (host === "figma.com" || host.endsWith(".figma.com"))
    return (
      <svg
        viewBox="0 0 24 24"
        width="20"
        height="20"
        aria-hidden="true"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.7"
      >
        <rect x="5" y="2" width="14" height="7" rx="3.5" />
        <path d="M12 2v16.5a3.5 3.5 0 1 1-3.5-3.5H12H8.5a3.5 3.5 0 0 1 0-7" />
        <circle cx="15.5" cy="12.5" r="3.5" />
      </svg>
    );
  return <Link2 size={18} aria-hidden="true" />;
}
export function ContextPanel({ thread, command, showHeading = true }: Props & { showHeading?: boolean }) {
  const [adding, setAdding] = useState(false);
  const [url, setUrl] = useState("");
  const [error, setError] = useState("");
  const links = jobsFor(thread).context;
  return (
    <section className="work-panel-ui">
      {showHeading ? <PanelContentHeader title="Links" actions={<PanelAddAction
        label="Add link" open={adding} onToggle={() => setAdding(!adding)}
      />} /> : <div className="flex justify-end"><PanelAddAction compact
        label="Add link" open={adding} onToggle={() => setAdding(!adding)}
      /></div>}

      {adding && (
        <SubmitField
          onSubmit={async () => {
            setError("");
            const added = await runAction(() => {
              const address = new URL(url.trim());
              const label = `${address.hostname.replace(/^www\./, "")}${address.pathname === "/" ? "" : address.pathname}`.slice(0, 120);
              return command("add_link",{label,url:url.trim()});
            }, { onFormError: setError });
            if (added !== "ok") return;
            setUrl("");
            setAdding(false);
          }}
          error={error}
          type="url"
          label="Link URL"
          submitLabel="Add link"
          autoFocus
          value={url}
          onChange={setUrl}
          placeholder="Paste a link…"
          maxLength={2000}
          required
        />
      )}
      {links.length > 0 ? (
        <DividedList as="div" className="wp-link-list">
          {links.map((link: { id: string; label: string; url: string }) => (
            <ListRow key={link.id} href={link.url} singleLine
              icon={<PlatformIcon url={link.url} />}
              title={link.label}
            />
          ))}
        </DividedList>
      ) : !adding && <EmptyList message="No links yet." />}
    </section>
  );
}

export function ThreadArtifacts({
  thread,
  command,
  currentUserId,
  selectedRecordId,
  onOpenRecord,
  browsing = false,
  toolbar,
  list,
  onCloseDocument,
}: Props & {
  toolbar: HTMLElement | null;
  /** The thread's work, shown while no document is open. */
  list: ReactNode;
  browsing?: boolean;
  selectedRecordId?: string;
  onOpenRecord: (id: string) => void;
  onCloseDocument: () => void;
}) {
  const jobArtifacts = jobsFor(thread).artifacts;
  const documents = [
    ...jobArtifacts,
    ...thread.records.artifacts.filter((a: {id:string}) => !jobArtifacts.some((b: {id:string}) => a.id === b.id)),
  ];
  const selected = !browsing && documents.find(document => document.id === selectedRecordId || document.documentId === selectedRecordId);
  const revisionId = browsing ? null : revisionEntryId(selectedRecordId);
  // A run of revisions opens under its latest revision's id, as its timeline line does.
  const selectedRevision = revisionId ? revisionRuns(thread.conversation).find(entry => entry.entryId === revisionId) : undefined;
  const revised = selectedRevision && documents.find(document => [document.id, document.documentId].includes(selectedRevision.about?.id ?? ""));
  if (selectedRevision && thread.projectId) return <RevisionArtifact key={selectedRevision.entryId} projectId={thread.projectId} entry={selectedRevision}
    onClose={onCloseDocument} onOpenCurrent={revised ? () => onOpenRecord(revised.id) : null} />;
  const documentId = selected
    ? selected.documentId || selected.id
    : !browsing && selectedRecordId?.startsWith("guidance:")
      ? selectedRecordId.slice("guidance:".length)
      : !browsing && selectedRecordId && /^[\da-f]{8}-[\da-f]{4}-[\da-f]{4}-[\da-f]{4}-[\da-f]{12}$/i.test(selectedRecordId)
        ? selectedRecordId
        : undefined;
  return documentId && thread.projectId ? <ThreadKnowledgeDocument key={documentId}
    projectId={thread.projectId} orgId={thread.orgId} documentId={documentId} currentUserId={currentUserId} currentThreadId={thread.id}
    onClose={onCloseDocument} onOpen={id => onOpenRecord(documents.find(record => (record.documentId || record.id) === id)?.id ?? `guidance:${id}`)} />
    : <section className="work-panel-ui artifact-workspace">{list}</section>;
}

export function ReleaseReview({
  toolbar,
  onOpenArtifact,
  thread,
  command,
  currentUserId,
  onFollowUp,
}: Props & {
  toolbar: HTMLElement | null;
  onOpenArtifact: (id: string) => void;
  onFollowUp: (text: string) => Promise<void>;
}) {
  const actor = currentUserId;
  const jobs = jobsFor(thread);
  const lifecycle = lifecycleFor(thread);
  const released = lifecycle.release.status === "verified";
  const release = thread.records.releases.find(
    (item: { revision: number }) => item.revision === thread.revision,
  );
  const releasedDate = lifecycle.release.verifiedAt || release?.at;
  const releasedAt = releasedDate ? formatHistoryDate(releasedDate) : "";
  const approvers = thread.members.filter((member: {id: string}) => lifecycle.release.requiredReviewerIds.includes(member.id));
  const snapshot = thread.records.prototypes.find(
    (item: { revision: number }) => item.revision === thread.revision,
  );
  const evidence = [
    ...thread.records.artifacts.filter((item: { id: string }) =>
      snapshot?.artifactIds.includes(item.id),
    ),
    ...jobs.artifacts,
  ];
  return (
    <section
      className={`work-panel-ui wp-release${released ? " is-released" : ""}`}
    >
      <PanelContentHeader title={`Version ${lifecycle.versions.find((v: any) => v.id === lifecycle.currentVersionId)?.number || thread.revision}`} />
      {toolbar && createPortal(
        <div className="release-header-actions">
        <div role="group" className="release-approval-pills" aria-label="Release approvals">{approvers.map((member: {id:string;name:string}) => {
          const review = lifecycle.reviews.find((r: any) => r.versionId === lifecycle.currentVersionId && r.actorId === member.id);
          return <ArtifactReviewPill key={member.id} name={member.name} own={member.id === actor}
            draftIdentity={[thread.id,"release",lifecycle.currentVersionId,member.id,"review"]}
            review={{reviewerId:member.id,status:review?.decision?.replaceAll("-","_") || "pending",comment:review?.comment}}
            editable={!["deploying","verifying","verified"].includes(lifecycle.release.status)} cancellable={false}
            onCancel={() => {}}
            onDecision={(status,comment)=>command(status === "pending"?"withdraw_review":"review",{decision:status,comment,revision:thread.revision})}/>
        })}</div>
        </div>, toolbar
      )}

      <div className="release-summary">
        <p className="release-brief">{snapshot?.brief || thread.brief}</p>
        {released && releasedDate && <div className="release-signal-meta"><time dateTime={releasedDate}>{releasedAt}</time></div>}
      </div>
      <LifecyclePanel thread={thread} command={command} currentUserId={currentUserId} context="release" />
      {released && <ReleaseLifecycle thread={thread} command={command} currentUserId={currentUserId} onFollowUp={onFollowUp} />}
      <section className="release-artifacts" aria-label="Release artifacts">
        <PanelContentHeader title="Artifacts" />

        <FileList files={evidence} onOpen={onOpenArtifact} />
      </section>
    </section>
  );
}
