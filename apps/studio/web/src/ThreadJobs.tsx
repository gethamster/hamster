import { useVersionSelection } from "./components/useVersionSelection";
import { LifecyclePanel } from "./LifecyclePanel";
import { lifecycleFor, updateLifecycle } from "./lifecycle.mjs";
import { VersionPicker } from "./components/VersionPicker";
import { ListRow } from "./components/ListRow";
import { DividedList } from "./components/DividedList";
import { SubmitField } from "./components/SubmitField";
import { PageTabs } from "./components/PageTabs";
import { FileList } from "./components/FileList";
import { formatHistoryDate } from "./history-timeline.mjs";
import { displayTitle } from "./display-title.mjs";
import { memberName } from "./member-name.mjs";
import { PageContent } from "./components/PageContent";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { ReleaseLifecycle } from "./ReleaseLifecycle";
import { request, type ThreadCommand } from "./api";
import { MarkdownView } from "./MarkdownView";
import { documentBody, splitFrontmatter } from "./markdown.mjs";
import { artifactVersions } from "./artifact-edits.mjs";
import { PanelAddAction } from "./components/PanelAddAction";
import { useEffect, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { ArtifactReviewPill, type ArtifactReview } from "./components/ArtifactReviewPill";
import { DocumentShareAction } from "./components/DocumentShareAction";
import { DocumentOverflowMenu } from "./components/DocumentOverflowMenu";
import { DocumentByline } from "./components/DocumentByline";
import { useDocumentView } from "./useDocumentView";
import { documentFacts } from "./knowledge.mjs";
import { Button } from "@/components/ui/button";
import { FileText, Link2 } from "lucide-react";
import "./WorkPanels.css";
import {
  jobsFor,
} from "./jobs.mjs";
import type { AcceptedKnowledge, ThreadDetail } from "./thread-shapes";
import type { DocumentView, SharedWith } from "./knowledge-types";
import { LoadingPulse } from "./components/LoadingPulse";
import { RevisionArtifact } from "./RevisionArtifact";
import { revisionEntryId } from "./thread-timeline.mjs";
import { userMessage } from "./api-errors.mjs";
import { runAction } from "./run-action";
import { useThreadAction } from "./thread-action";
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
export function ContextPanel({ thread, command }: Props) {
  const [adding, setAdding] = useState(false);
  const [url, setUrl] = useState("");
  const [error, setError] = useState("");
  const links = jobsFor(thread).context;
  return (
    <section className="work-panel-ui">
      <PanelContentHeader title="Links" actions={<PanelAddAction
        label="Add link"
        open={adding}
        onToggle={() => setAdding(!adding)}
      />} />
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
      <DividedList as="div" className="wp-link-list">
        {links.map((link: { id: string; label: string; url: string }) => (
          <ListRow key={link.id} href={link.url} singleLine
            icon={<PlatformIcon url={link.url} />}
            title={link.label}
          />
        ))}
      </DividedList>
    </section>
  );
}

type DocumentRecord = {
  version?: number;
  id: string;
  title: string;
  body: string;
  status?: string;
  approverId?: string;
  producer?: string;
  revision?: number;
  content?: string;
  path?: string;
  knowledgeRevision?: string;
  deleted?: boolean;
  documentId?: string;
  permissions?: {edit?:boolean;approve?:boolean;review?:boolean;requestReview?:boolean};
  reviews?: ArtifactReview[];
};
function ArtifactContent({ title, byline, children }: { title: string; byline?: ReactNode; children: ReactNode }) {
  return <PageContent className="artifact-document" spacing="responsive">
    <div className="artifact-document-scroll">
      <PanelContentHeader title={title} />
      {byline}
      {children}
    </div>
  </PageContent>;
}

/** The document's people and secondary actions in the page toolbar: Share, then its source,
 * path and revision behind the overflow menu. */
function DocumentActions({ thread, documentId, standing, currentUserId, title, content, path, revision, sharedWith, onShared }: {
  thread: ThreadDetail; documentId: string; standing: string; currentUserId: string; title: string; content: string;
  path?: string | null; revision?: string | null; sharedWith: SharedWith[] | null; onShared: () => void;
}) {
  return <>
    {thread.projectId && sharedWith && <DocumentShareAction projectId={thread.projectId} documentId={documentId} orgId={thread.orgId}
      standing={standing} currentUserId={currentUserId} sharedWith={sharedWith} onShared={onShared} />}
    <DocumentOverflowMenu title={title} content={content} path={path} revision={revision} />
  </>;
}

function GuidanceArtifact({ thread, guidance, toolbar, currentUserId }: { thread: ThreadDetail; guidance: AcceptedKnowledge; toolbar: HTMLElement | null; currentUserId: string }) {
  const { fileId, revision } = guidance;
  const projectId = thread.projectId!;
  const [result, setResult] = useState<{ content: string; type?: string | null } | { error: string }>();
  const [reload, setReload] = useState(0);
  const current = useDocumentView(projectId, fileId, reload);
  useEffect(() => {
    const controller = new AbortController();
    const path = `/api/v1/projects/${encodeURIComponent(projectId)}/knowledge/documents/${encodeURIComponent(fileId)}`;
    void request<DocumentView>(`${path}?revision=${encodeURIComponent(revision)}`, { signal: controller.signal })
      .then(({ document }) => {
        if (!controller.signal.aborted) setResult({ content: document.content, type: document.type });
      })
      .catch(error => {
        if (!controller.signal.aborted) setResult({ error: userMessage(error, "The document is unavailable. Refresh the page.") });
      });
    return () => controller.abort();
  }, [projectId, fileId, revision]);

  const content = result && "content" in result ? result.content : "";
  const shown = documentBody(splitFrontmatter(content).body);
  const title = guidance.title?.trim() || shown.heading || displayTitle(guidance, "Document");
  return <>
    <ArtifactContent title={title} byline={<DocumentByline type={result && "type" in result ? result.type : null} standing="accepted" />}>
      {guidance.appliesTo?.length > 0 && <p className="artifact-source">Applies to: {guidance.appliesTo.join(", ")}</p>}
      {!result ? <LoadingPulse label="Loading document…" /> : "error" in result
        ? <p role="alert">{result.error}</p>
        : <MarkdownView content={shown.body} frontmatter={false} />}
    </ArtifactContent>
    {toolbar && createPortal(<div className="artifact-approval-toolbar">
      <DocumentActions thread={thread} documentId={fileId} standing="accepted" currentUserId={currentUserId} title={title}
        content={content} path={guidance.path} revision={revision} sharedWith={current?.sharedWith ?? null} onShared={() => setReload(n => n + 1)} />
    </div>, toolbar)}
  </>;
}

function ArtifactDocument({
  thread,
  record,
  command,
  currentUserId,
  toolbar,
}: Props & {
  toolbar: HTMLElement | null;
  record: DocumentRecord;
}) {
  const runThreadAction = useThreadAction();
  const [selectedVersion, setSelectedVersion] = useVersionSelection(`${thread.id}:artifact:${record.id}`);
  const [reload, setReload] = useState(0);
  const documentId = record.documentId || record.id;
  const current = useDocumentView(thread.projectId, documentId, reload);
  const versions = artifactVersions(record);
  const historical = selectedVersion === "latest" ? undefined : versions.find((v: {version: number}) => String(v.version) === selectedVersion);
  const displayed = historical || record;
  const canApprove=record.permissions?.approve===true;
  // Per-version reviews asked before Share replaced them still show until they are completed.
  const reviews = (record.reviews ?? []).filter((review: { status: string }) => ["pending", "approved", "changes_requested"].includes(review.status));
  const content = displayed.content || displayed.body || "";
  const shown = documentBody(splitFrontmatter(content).body);
  const title = displayed.title?.trim() || shown.heading || displayTitle({ path: record.path }, "Document");
  const own = documentFacts(content);
  // The knowledge read knows the current version's standing and people; an earlier version shows its own.
  const facts = !historical && current ? { type: current.document.type ?? own.type, standing: current.document.standing } : own;
  const revision = String(historical?.revision || record.knowledgeRevision || "");
  return (
    <>
      <ArtifactContent title={title} byline={<>
        <DocumentByline type={facts.type} standing={facts.standing}
          proposedBy={historical ? null : current?.proposedBy} waitingOn={historical ? undefined : current?.waitingOn} />
        {record.deleted && <p className="artifact-source">Removed from published knowledge.</p>}
      </>}>
        <MarkdownView content={shown.body} frontmatter={false} />
      </ArtifactContent>
      {toolbar && createPortal(
        <div className="artifact-approval-toolbar">
          <VersionPicker value={selectedVersion} onChange={setSelectedVersion} versions={[{value: "latest", label: `v${record.version || 1}`}, ...versions.slice(0, -1).reverse().map((v: {version:number}) => ({value: String(v.version), label: `v${v.version}`}))]} />
          {reviews.map((review: ArtifactReview) => (
            <ArtifactReviewPill key={review.reviewerId} review={review}
              draftIdentity={[thread.id,"artifact",record.id,String(record.version || 1),review.reviewerId,"review"]}
              name={memberName(thread.members, review.reviewerId, "Reviewer")}
              own={review.reviewerId === currentUserId} editable={!historical && canApprove}
              onDecision={(status,comment)=>command(status === "pending"?"withdraw_review":"review",{artifactId:record.id,decision:status,comment,version:historical?.version||record.version||1})}
              onCancel={() => { void runThreadAction(() => command("withdraw_review",{artifactId:record.id,reviewerId:review.reviewerId}), { toastId: "artifact:cancel-review" }); }}
            />
          ))}
          <DocumentActions thread={thread} documentId={documentId} standing={facts.standing} currentUserId={currentUserId} title={title}
            content={content} path={record.path} revision={revision}
            sharedWith={!historical && !record.deleted ? current?.sharedWith ?? null : null} onShared={() => setReload(n => n + 1)} />
        </div>, toolbar
      )}
    </>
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
}: Props & {
  toolbar: HTMLElement | null;
  /** The thread's work, shown while no document is open. */
  list: ReactNode;
  browsing?: boolean;
  selectedRecordId?: string;
  onOpenRecord: (id: string) => void;
}) {
  const jobArtifacts = jobsFor(thread).artifacts;
  const documents: DocumentRecord[] = [
    ...jobArtifacts,
    ...thread.records.artifacts.filter((a: {id:string}) => !jobArtifacts.some((b: {id:string}) => a.id === b.id)),
  ];
  const guidance = thread.projectId ? (thread.acceptedKnowledge ?? []).map(record => ({
    id: `guidance:${record.fileId}`,
    title: displayTitle(record),
    producer: record.type?.toLowerCase() === "lesson" && record.standing !== "accepted" ? "Lesson to know" : "Accepted guidance",
    record,
  })) : [];
  const selected = !browsing && documents.find(document => document.id === selectedRecordId);
  const selectedGuidance = !browsing && guidance.find(document => document.id === selectedRecordId);
  // A revision line opened from the timeline: that version's changes.
  const revisionId = browsing ? null : revisionEntryId(selectedRecordId);
  const selectedRevision = revisionId ? (thread.conversation ?? []).find(entry => entry.entryId === revisionId) : undefined;
  const revised = selectedRevision && documents.find(document => [document.id, document.documentId].includes(selectedRevision.about?.id ?? ""));
  return (
    <section className="work-panel-ui artifact-workspace">
      {selected ? (
        <ArtifactDocument
          key={selected.id}
          toolbar={toolbar}
          thread={thread}
          record={selected}
          command={command}
          currentUserId={currentUserId}
        />
      ) : selectedRevision && thread.projectId ? (
        <RevisionArtifact key={selectedRevision.entryId} projectId={thread.projectId} entry={selectedRevision}
          onOpenCurrent={revised ? () => onOpenRecord(revised.id) : null} />
      ) : selectedGuidance && thread.projectId ? (
        <GuidanceArtifact key={`${thread.projectId}:${selectedGuidance.id}:${selectedGuidance.record.revision}`}
          thread={thread} guidance={selectedGuidance.record} toolbar={toolbar} currentUserId={currentUserId} />
      ) : list}
    </section>
  );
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
  const evidence: DocumentRecord[] = [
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
