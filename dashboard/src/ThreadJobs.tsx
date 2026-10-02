import { useVersionSelection } from "./components/useVersionSelection";
import { LifecyclePanel } from "./LifecyclePanel";
import { lifecycleFor, updateLifecycle } from "./lifecycle.mjs";
import { VersionPicker } from "./components/VersionPicker";
import { PillPicker } from "./components/PillPicker";
import { ListRow } from "./components/ListRow";
import { DividedList } from "./components/DividedList";
import { SubmitField } from "./components/SubmitField";
import { PageTabs } from "./components/PageTabs";
import { FileList } from "./components/FileList";
import { formatHistoryDate } from "./history-timeline.mjs";
import { PageContent } from "./components/PageContent";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { ReleaseLifecycle } from "./ReleaseLifecycle";
import { FileBrowser } from "./components/FileBrowser";
import { currentUserId } from "./approval-identity.mjs";
import {
  ArtifactEditor,
  plainDocument,
  type ArtifactEditorValue,
} from "./ArtifactEditor";
import {
  artifactDraftFor,
  artifactVersions,
  saveArtifactDraft,
  submitArtifactDraft,
} from "./artifact-edits.mjs";
import { PanelAddAction } from "./components/PanelAddAction";
import { useState } from "react";
import { createPortal } from "react-dom";
import { ArtifactReviewPill, type ArtifactReview } from "./components/ArtifactReviewPill";
import { ArtifactApprovalAction } from "./components/ArtifactApprovalAction";
import { Button } from "@/components/ui/button";
import { FileText, Link2 } from "lucide-react";
import "./WorkPanels.css";
import { Input } from "@/components/ui/input";
import {
  jobsFor,
  addContext,
  configureBuild,
  setArtifactReview,
  artifactReviews,
  requestArtifactReview,
  cancelArtifactReview,
} from "./jobs.mjs";
import { createThread, transition } from "./workflow.mjs";
type Thread = ReturnType<typeof createThread>;
type Props = {
  thread: Thread;
  update: (t: Thread) => void;
  onError: (e: string) => void;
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
  if (host === "slack.com" || host.endsWith(".slack.com"))
    return (
      <svg
        viewBox="0 0 24 24"
        width="20"
        height="20"
        aria-hidden="true"
        stroke="currentColor"
        strokeWidth="4"
        strokeLinecap="round"
      >
        <path d="M8 3v7M3 8h1M14 3h1M14 8h7M21 14v1M16 14v7M8 21h1M3 16h7" />
      </svg>
    );
  return <Link2 size={18} aria-hidden="true" />;
}
export function ContextPanel({ thread, update, onError }: Props) {
  const [adding, setAdding] = useState(false);
  const [url, setUrl] = useState("");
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
          onSubmit={() => {
            try {
              const address = new URL(url.trim());
              const label = `${address.hostname.replace(/^www\./, "")}${address.pathname === "/" ? "" : address.pathname}`.slice(0, 120);
              update(addContext(thread, label, url.trim()));
              setUrl("");
              setAdding(false);
              onError("");
            } catch (error) {
              onError((error as Error).message);
            }
          }}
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
export function BuildSetup({
  thread,
  update,
  onError,
  done,
}: Props & { done: () => void }) {
  const setup = jobsFor(thread).build;
  const [mode, setMode] = useState(setup.mode),
    [app, setApp] = useState(setup.app),
    [repo, setRepo] = useState(setup.repository),
    [kind, setKind] = useState(thread.previewKind || "calculator");
  return (
    <section className="job-form">
      <PanelContentHeader title="Build setup" />
      <p className="brief-copy">{thread.brief}</p>
      <form
        onSubmit={(e) => {
          e.preventDefault();
          try {
            const configured = configureBuild(thread, mode, app, repo, kind);
            update(transition(configured, "build", "owner"));
            onError("");
            done();
          } catch (e) {
            onError((e as Error).message);
          }
        }}
      >
        <label>
          Build in
          <PillPicker ariaLabel="Build in" value={mode} onChange={setMode}
            options={[{ value: "new", label: "A new app" }, { value: "existing", label: "An existing app" }]} />
        </label>
        {mode === "existing" && (
          <label>
            App name
            <Input
              value={app}
              onChange={(e) => setApp(e.target.value)}
              placeholder="Customer portal"
              maxLength={120}
              required
            />
          </label>
        )}
        <label>
          Interactive sample
          <PillPicker ariaLabel="Interactive sample" value={kind} onChange={setKind}
            options={[
              { value: "calculator", label: "Calculator" },
              { value: "ideas", label: "Ideas inbox" },
              { value: "notes", label: "Decision notes" },
              { value: "estimate", label: "Project estimator" },
            ]} />
        </label>
        <details>
          <summary>Use a GitHub repository</summary>
          <label>
            Repository URL
            <Input
              type="url"
              value={repo}
              onChange={(e) => setRepo(e.target.value)}
              placeholder="https://github.com/your-team/app"
              maxLength={2000}
            />
          </label>
        </details>
        <Button type="submit">Agree brief & build prototype</Button>
      </form>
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
  document?: ArtifactEditorValue["document"];
};
function ArtifactDocument({
  thread,
  record,
  update,
  onError,
  onOpenRecord,
  toolbar,
  onAddReviewer,
}: Props & {
  toolbar: HTMLElement | null;
  onAddReviewer: () => void;
  record: DocumentRecord;
  onOpenRecord?: (id: string, updated?: Thread) => void;
}) {
  const [selectedVersion, setSelectedVersion] = useVersionSelection(`${thread.id}:artifact:${record.id}`);
  const versions = artifactVersions(record);
  const historical = selectedVersion === "latest" ? undefined : versions.find((v: {version: number}) => String(v.version) === selectedVersion);
  const draft = artifactDraftFor(thread, record.id);
  const current = draft || record;
  const displayed = historical || current;
  const [title, setTitle] = useState(current.title);
  const [latestContent, setLatestContent] = useState<ArtifactEditorValue>(
    () => ({
      body: current.body,
      document: current.document ?? plainDocument(current.body),
    }),
  );
  const [contentEdited, setContentEdited] = useState(false);
  const hasEdits =
    !!draft ||
    contentEdited ||
    (!!title.trim() && title.trim() !== current.title);
  const reviews = artifactReviews(historical || record).filter((review: { status: string }) => ["pending", "approved", "changes_requested"].includes(review.status));
  const nameFor = (id?: string) =>
    thread.members.find((member: { id: string }) => member.id === id)?.name;
  const save = (value: ArtifactEditorValue, nextTitle = title) => {
    setLatestContent(value);
    setContentEdited(true);
    try {
      update(
        saveArtifactDraft(thread, record.id, {
          ...value,
          title: nextTitle.trim() || current.title,
        }),
      );
      onError("");
    } catch (error) {
      onError((error as Error).message);
    }
  };
  return (
    <PageContent className="artifact-document" spacing="responsive">
      <div className="artifact-document-scroll">
        <PanelContentHeader title={<Input
          className="artifact-document-title panel-title-typography"
          aria-label="Document title"
          readOnly={!!historical}
          value={historical ? historical.title : title}
          maxLength={120}
          onChange={(event) => { setTitle(event.target.value); save(latestContent, event.target.value); }}
          onBlur={() => {
            const nextTitle = title.trim();
            if (!nextTitle) {
              setTitle(current.title);
              return;
            }
            if (nextTitle !== current.title) {
              try {
                update(
                  saveArtifactDraft(thread, record.id, {
                    title: nextTitle,
                    ...latestContent,
                  }),
                );
                onError("");
              } catch (error) {
                onError((error as Error).message);
              }
            }
          }}
        />} />
        <ArtifactEditor
          key={selectedVersion}
          readOnly={!!historical}
          body={displayed.body}
          document={displayed.document}
          onChange={save}
        />
      </div>
      {toolbar && createPortal(
        <div className="artifact-approval-toolbar">
          <VersionPicker value={selectedVersion} onChange={setSelectedVersion} versions={[{value: "latest", label: `v${record.version || 1}${draft ? " · Draft" : ""}`}, ...versions.slice(0, -1).reverse().map((v: {version:number}) => ({value: String(v.version), label: `v${v.version}`}))]} />
          {reviews.map((review: ArtifactReview) => (
            <ArtifactReviewPill key={review.reviewerId} review={review}
              draftIdentity={[thread.id,"artifact",record.id,String(record.version || 1),review.reviewerId,"review"]}
              name={nameFor(review.reviewerId) || "Reviewer"}
              own={review.reviewerId === currentUserId} editable={!historical && !hasEdits}
              onDecision={(status, comment) => {
                try { update(setArtifactReview(thread, record.id, currentUserId, status, comment, record.version || 1)); onError(""); return true; }
                catch (error) { onError((error as Error).message); return false; }
              }}
              onCancel={() => {
                try { update(cancelArtifactReview(thread, record.id, review.reviewerId)); onError(""); }
                catch (error) { onError((error as Error).message); }
              }} />
          ))}
          {!historical && <ArtifactApprovalAction
            members={thread.members}
            currentUserId={currentUserId}
            excludedReviewerIds={hasEdits ? [] : reviews.map((review: { reviewerId: string }) => review.reviewerId)}
            onAddReviewer={onAddReviewer}
            onRequest={(approver) => {
              try {
                if (record.status === "draft" && artifactReviews(record).length === 0) {
                  update(requestArtifactReview(thread, record.id, approver));
                  setContentEdited(false);
                } else if (hasEdits || !record.status) {
                  const saved = saveArtifactDraft(thread, record.id, {
                    title: title.trim() || current.title, ...latestContent,
                  });
                  const next = submitArtifactDraft(saved, record.id, approver);
                  update(next);
                  setContentEdited(false);
                  onOpenRecord?.(record.id, next);
                } else {
                  update(requestArtifactReview(thread, record.id, approver));
                }
                onError("");
              } catch (error) { onError((error as Error).message); }
            }}
          />
          }
        </div>, toolbar
      )}
    </PageContent>
  );
}
export function ThreadArtifacts({
  thread,
  update,
  onError,
  selectedRecordId,
  onOpenRecord,
  browsing = false,
  toolbar,
  onAddReviewer,
}: Props & {
  toolbar: HTMLElement | null;
  onAddReviewer: () => void;
  browsing?: boolean;
  selectedRecordId?: string;
  onOpenRecord?: (id: string, updated?: Thread) => void;
}) {
  const [selectedId, setSelectedId] = useState("");
  const documents: DocumentRecord[] = [
    ...jobsFor(thread).artifacts,
    ...thread.records.artifacts.filter((a: {id:string}) => !jobsFor(thread).artifacts.some((b: {id:string}) => a.id === b.id)),
  ];
  const selected =
    !browsing &&
    documents.find(
      (document) => document.id === (selectedRecordId || selectedId),
    );
  return (
    <section className="work-panel-ui artifact-workspace">
      {selected ? (
        <ArtifactDocument
          key={selected.id}
          toolbar={toolbar}
          thread={thread}
          record={selected}
          onAddReviewer={onAddReviewer}
          update={update}
          onError={onError}
          onOpenRecord={onOpenRecord}
        />
      ) : (
        <FileBrowser key={thread.id}
          files={documents.map((document) => ({
            ...document,
            title:
              artifactDraftFor(thread, document.id)?.title || document.title,
          }))}
          onOpen={(id) => {
            setSelectedId(id);
            onOpenRecord?.(id);
          }}
        />
      )}
    </section>
  );
}
export function ReleaseReview({
  toolbar,
  onOpenArtifact,
  thread,
  update,
  onError,
  onFollowUp,
}: Props & {
  toolbar: HTMLElement | null;
  onOpenArtifact: (id: string) => void;
  onFollowUp: (text: string) => void;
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
        <div className="release-approval-pills" aria-label="Release approvals">{approvers.map((member: {id:string;name:string}) => {
          const review = lifecycle.reviews.find((r: any) => r.versionId === lifecycle.currentVersionId && r.actorId === member.id);
          return <ArtifactReviewPill key={member.id} name={member.name} own={member.id === actor}
            draftIdentity={[thread.id,"release",lifecycle.currentVersionId,member.id,"review"]}
            review={{reviewerId:member.id,status:review?.decision?.replaceAll("-","_") || "pending",comment:review?.comment}}
            editable={!["deploying","verifying","verified"].includes(lifecycle.release.status)} cancellable={false}
            onCancel={() => {}}
            onDecision={(status,comment) => {try {update(updateLifecycle(thread,status === "pending" ? {type:"review/remove",actorId:actor} : {type:"review/record",actorId:actor,decision:status.replaceAll("_","-"),comment}));onError("");return true;} catch(e) {onError((e as Error).message);return false;}}}/>
        })}</div>
        </div>, toolbar
      )}

      <div className="release-summary">
        <p className="release-brief">{snapshot?.brief || thread.brief}</p>
        {released && releasedDate && <div className="release-signal-meta"><time dateTime={releasedDate}>{releasedAt}</time></div>}
      </div>
      <LifecyclePanel thread={thread} update={update} context="release" />
      {released && <ReleaseLifecycle thread={thread} update={update} onError={onError} onFollowUp={onFollowUp} />}
      <section className="release-artifacts" aria-label="Release artifacts">
        <PanelContentHeader title="Artifacts" />

        <FileList files={evidence} onOpen={onOpenArtifact} />
      </section>
    </section>
  );
}
