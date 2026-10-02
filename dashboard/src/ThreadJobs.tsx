import { PageContent } from "./components/PageContent";
import { PanelActions } from "./components/PanelActions";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { ReleaseLifecycle } from "./ReleaseLifecycle";
import { FileList } from "./components/FileList";
import { currentUserId } from "./approval-identity.mjs";
import {
  ArtifactEditor,
  plainDocument,
  type ArtifactEditorValue,
} from "./ArtifactEditor";
import {
  artifactDraftFor,
  saveArtifactDraft,
  submitArtifactDraft,
} from "./artifact-edits.mjs";
import { PanelAddAction } from "./components/PanelAddAction";
import { useRef, useState } from "react";
import { createPortal } from "react-dom";
import { ArtifactReviewPill, type ArtifactReview } from "./components/ArtifactReviewPill";
import { ArtifactApprovalAction } from "./components/ArtifactApprovalAction";
import { Button } from "@/components/ui/button";
import { FileText, Link2, ArrowUpRight, Grid2X2, List } from "lucide-react";
import "./WorkPanels.css";
import { Input } from "@/components/ui/input";
import {
  jobsFor,
  addContext,
  configureBuild,
  createArtifact,
  setArtifactReview,
  artifactReviews,
  requestArtifactReview,
  cancelArtifactReview,
  setSecondApprover,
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
        <form
          className="wp-link-form"
          onSubmit={(e) => {
            e.preventDefault();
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
        >
          <Input
            type="url"
            aria-label="Link URL"
            autoFocus
            value={url}
            onChange={(e) => setUrl(e.target.value)}
            placeholder="Paste a link…"
            maxLength={2000}
            required
          />
          <Button type="submit" size="sm" disabled={!url.trim()}>
            Add link
          </Button>
        </form>
      )}
      <div className="wp-link-list">
        {links.map((link: { id: string; label: string; url: string }) => (
          <a
            className="wp-link"
            key={link.id}
            href={link.url}
            target="_blank"
            rel="noreferrer"
          >
            <span className="wp-platform">
              <PlatformIcon url={link.url} />
            </span>
            <span className="wp-link-copy">
              <strong>{link.label}</strong>
              <span>{new URL(link.url).hostname}</span>
            </span>
            <ArrowUpRight size={15} aria-hidden="true" />
          </a>
        ))}
      </div>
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
          <select value={mode} onChange={(e) => setMode(e.target.value)}>
            <option value="new">A new app</option>
            <option value="existing">An existing app</option>
          </select>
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
          <select value={kind} onChange={(e) => setKind(e.target.value)}>
            <option value="calculator">Calculator</option>
            <option value="ideas">Ideas inbox</option>
            <option value="notes">Decision notes</option>
            <option value="estimate">Project estimator</option>
          </select>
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
  const draft = artifactDraftFor(thread, record.id);
  const current = draft || record;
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
  const reviews = artifactReviews(record).filter((review: { status: string }) => ["pending", "approved", "changes_requested"].includes(review.status));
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
    <article className="artifact-document">
      <div className="artifact-document-scroll">
        <Input
          className="artifact-document-title"
          aria-label="Document title"
          value={title}
          maxLength={120}
          onChange={(event) => setTitle(event.target.value)}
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
        />
        <ArtifactEditor
          body={current.body}
          document={current.document}
          onChange={save}
        />
      </div>
      {toolbar && createPortal(
        <div className="artifact-approval-toolbar">
          {reviews.map((review: ArtifactReview) => (
            <ArtifactReviewPill key={review.reviewerId} review={review}
              name={nameFor(review.reviewerId) || "Reviewer"}
              own={review.reviewerId === currentUserId} editable={!hasEdits}
              onDecision={(status, comment) => {
                try { update(setArtifactReview(thread, record.id, currentUserId, status, comment)); onError(""); }
                catch (error) { onError((error as Error).message); }
              }}
              onCancel={() => {
                try { update(cancelArtifactReview(thread, record.id, review.reviewerId)); onError(""); }
                catch (error) { onError((error as Error).message); }
              }} />
          ))}
          <ArtifactApprovalAction
            members={thread.members}
            currentUserId={currentUserId}
            excludedReviewerIds={hasEdits ? [] : reviews.map((review: { reviewerId: string }) => review.reviewerId)}
            onAddReviewer={onAddReviewer}
            onRequest={(approver) => {
              try {
                if (hasEdits || !record.status) {
                  const saved = saveArtifactDraft(thread, record.id, {
                    title: title.trim() || current.title, ...latestContent,
                  });
                  const next = submitArtifactDraft(saved, record.id, approver);
                  update(next);
                  onOpenRecord?.(jobsFor(next).artifacts.at(-1)!.id, next);
                } else {
                  update(requestArtifactReview(thread, record.id, approver));
                }
                onError("");
              } catch (error) { onError((error as Error).message); }
            }}
          />
        </div>, toolbar
      )}
    </article>
  );
}
export function ThreadArtifacts({
  thread,
  update,
  onError,
  creating,
  onCreatingChange,
  selectedRecordId,
  onOpenRecord,
  browsing = false,
  toolbar,
  onAddReviewer,
}: Props & {
  toolbar: HTMLElement | null;
  onAddReviewer: () => void;
  creating: boolean;
  onCreatingChange: (creating: boolean) => void;
  browsing?: boolean;
  selectedRecordId?: string;
  onOpenRecord?: (id: string, updated?: Thread) => void;
}) {
  const [fileView, setFileView] = useState<"list" | "grid">("grid");
  const formRef = useRef<HTMLFormElement>(null);
  const [title, setTitle] = useState("");
  const [content, setContent] = useState<ArtifactEditorValue>({
    body: "",
    document: { type: "doc", content: [{ type: "paragraph" }] },
  });
  const [selectedId, setSelectedId] = useState("");
  const documents: DocumentRecord[] = [
    ...jobsFor(thread).artifacts,
    ...thread.records.artifacts,
  ];
  const selected =
    !browsing &&
    documents.find(
      (document) => document.id === (selectedRecordId || selectedId),
    );
  const requestApproval = (approver: string) => {
    if (!formRef.current?.reportValidity()) return;
    try {
      const next = createArtifact(
        thread,
        title,
        content.body,
        approver,
        content.document,
      );
      const id = jobsFor(next).artifacts.at(-1)!.id;
      setSelectedId(id);
      update(next);
      onOpenRecord?.(id, next);
      onCreatingChange(false);
      setTitle("");
      setContent({
        body: "",
        document: { type: "doc", content: [{ type: "paragraph" }] },
      });
      onError("");
    } catch (error) {
      onError((error as Error).message);
    }
  };
  return (
    <section className="work-panel-ui artifact-workspace">
      {creating ? (
        <form
          ref={formRef}
          className="artifact-document"
          onSubmit={(event) => event.preventDefault()}
        >
          <div className="artifact-document-scroll">
            <Input
              autoFocus
              className="artifact-document-title"
              aria-label="Document title"
              placeholder="Untitled"
              value={title}
              onChange={(event) => setTitle(event.target.value)}
              maxLength={120}
              required
            />
            <ArtifactEditor
              key="new-artifact"
              {...content}
              onChange={setContent}
            />
          </div>
          {toolbar && createPortal(
            <ArtifactApprovalAction
              members={thread.members}
              currentUserId={currentUserId}
              onAddReviewer={onAddReviewer}
              onRequest={requestApproval}
            />, toolbar
          )}
        </form>
      ) : selected ? (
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
        <PageContent spacing="responsive"><PanelContentHeader title="Artifacts" actions={
          <PanelActions ariaLabel="Artifact view" items={[
            { label: "Grid view", icon: Grid2X2, active: fileView === "grid", onClick: () => setFileView("grid") },
            { label: "List view", icon: List, active: fileView === "list", onClick: () => setFileView("list") },
          ]} />
        } />
        <FileList view={fileView}
          files={documents.map((document) => ({
            ...document,
            title:
              artifactDraftFor(thread, document.id)?.title || document.title,
          }))}
          onOpen={(id) => {
            setSelectedId(id);
            onOpenRecord?.(id);
          }}
        /></PageContent>
      )}
    </section>
  );
}
export function ReleaseReview({
  thread,
  update,
  onError,
  openPrototype,
  onFollowUp,
}: Props & {
  openPrototype: () => void;
  onFollowUp: (text: string) => void;
}) {
  const actor = currentUserId;
  const jobs = jobsFor(thread);
  const approval = thread.records.approvals.find(
    (item: { status: string; revision: number }) =>
      item.revision === thread.revision && item.status === "pending",
  );
  const pending = !!approval;
  const completedApproval = thread.records.approvals.find(
    (item: { status: string; revision: number }) =>
      item.revision === thread.revision && item.status === "approved",
  );
  const released = thread.phase === "released";
  const release = thread.records.releases.find(
    (item: { revision: number }) => item.revision === thread.revision,
  );
  const releasedAt = release
    ? new Date(release.at).toLocaleDateString(undefined, {
        month: "short",
        day: "numeric",
      })
    : "";
  const reviewers = thread.members.filter(
    (member: { role: string }) => member.role === "reviewer",
  );
  const approvers = jobs.secondApprover
    ? thread.members.filter((member: { id: string }) =>
        ["owner", jobs.secondApprover].includes(member.id),
      )
    : reviewers.length
      ? reviewers
      : thread.members.filter(
          (member: { id: string }) => member.id === "owner",
        );
  const signed = (id: string) =>
    jobs.signoffs.some((signoff: { actor: string }) => signoff.actor === id);
  const allowed = jobs.secondApprover
    ? ["owner", jobs.secondApprover].includes(actor) && !signed(actor)
    : reviewers.length
      ? reviewers.some((member: { id: string }) => member.id === actor)
      : actor === "owner";
  const snapshot = thread.records.prototypes.find(
    (item: { revision: number }) => item.revision === thread.revision,
  );
  const evidence: DocumentRecord[] = [
    ...thread.records.artifacts.filter((item: { id: string }) =>
      snapshot?.artifactIds.includes(item.id),
    ),
    ...jobs.artifacts,
  ];
  const approvedNames = thread.members
    .filter(
      (member: { id: string }) =>
        completedApproval?.signoffs?.some(
          (signoff: { actor: string }) => signoff.actor === member.id,
        ) ||
        completedApproval?.approvedBy === member.id ||
        (released && signed(member.id)),
    )
    .map((member: { name: string }) => member.name)
    .join(" and ");
  function apply(action: string) {
    try {
      update(transition(thread, action, actor));
      onError("");
    } catch (error) {
      onError((error as Error).message);
    }
  }
  return (
    <section
      className={`work-panel-ui wp-release${released ? " is-released" : ""}`}
    >
      <div className="wp-release-heading">
        <div>
          <h3>
            {released
              ? `Released v${thread.revision}`
              : `Version ${thread.revision}`}
          </h3>
          <span>
            {released
              ? [approvedNames && `Approved by ${approvedNames}`, releasedAt]
                  .filter(Boolean)
                  .join(" · ")
              : pending
                ? "Awaiting approval"
                : "Ready to request review"}
          </span>
        </div>
        <div className="wp-inline">
          <Button size="sm" variant="outline" onClick={openPrototype}>
            Preview <ArrowUpRight size={14} />
          </Button>
        </div>
      </div>
      {!released && (
        <section className="wp-release-section">
          <h4>Approvals</h4>
          {!released && (
            <label className="wp-policy">
              Second approver
              <select
                value={jobs.secondApprover}
                disabled={jobs.signoffs.length > 0}
                onChange={(e) => {
                  try {
                    update(setSecondApprover(thread, e.target.value));
                    onError("");
                  } catch (error) {
                    onError((error as Error).message);
                  }
                }}
              >
                <option value="">Not required</option>
                {thread.members
                  .filter((member: { id: string }) => member.id !== "owner")
                  .map((member: { id: string; name: string }) => (
                    <option key={member.id} value={member.id}>
                      {member.name}
                    </option>
                  ))}
              </select>
            </label>
          )}
          <div className="wp-approvers">
            {approvers.map((member: { id: string; name: string }) => (
              <div key={member.id}>
                <span className="wp-avatar">{member.name.slice(0, 1)}</span>
                <span>{member.name}</span>
                <small>
                  {signed(member.id) ||
                  completedApproval?.approvedBy === member.id
                    ? "Approved"
                    : released
                      ? "Not required"
                      : pending
                        ? "Awaiting approval"
                        : "Not requested"}
                </small>
              </div>
            ))}
          </div>
          {!jobs.secondApprover && reviewers.length > 1 && (
            <p className="wp-disclosure">One reviewer approval required.</p>
          )}
          {thread.members.length === 1 && !released && (
            <p className="wp-disclosure">
              Add a teammate to require a second approval.
            </p>
          )}
        </section>
      )}
      {!released && (
        <div className="wp-release-action">
          <Button
            disabled={pending && !allowed}
            onClick={() => apply(pending ? "release" : "review")}
          >
            {pending
              ? signed(actor)
                ? "Approval recorded"
                : jobs.secondApprover
                  ? "Approve this version"
                  : "Approve & release"
              : "Request release approval"}
          </Button>
        </div>
      )}
      {released && (
        <ReleaseLifecycle
          thread={thread}
          update={update}
          onError={onError}
          onFollowUp={onFollowUp}
        />
      )}
      <details
        className="wp-release-section release-evidence"
        open={released ? undefined : true}
      >
        <summary>Release evidence</summary>
        <div className="release-evidence-context">
          <p>{snapshot?.brief || thread.brief}</p>
          {snapshot?.feedback && (
            <p>
              <strong>Requested change</strong>
              <br />
              {snapshot.feedback}
            </p>
          )}
        </div>
        {evidence.length ? (
          <details className="release-supporting-files">
            <summary>Supporting files</summary>
            <div className="wp-evidence">
              {evidence.map((document) => (
                <details key={document.id}>
                  <summary>
                    <FileText size={15} />
                    <span>{document.title}</span>
                    <small>
                      {document.status === "approved"
                        ? "Approved"
                        : document.status === "pending"
                          ? "Pending"
                          : document.revision
                            ? `${document.producer} · v${document.revision}`
                            : `${document.producer} · Scope`}
                    </small>
                  </summary>
                  <p>{document.body}</p>
                </details>
              ))}
            </div>
          </details>
        ) : (
          <p className="wp-empty">No artifacts available for this version.</p>
        )}
      </details>
    </section>
  );
}
