import { useState, type ReactNode } from "react";
import { Button } from "@/components/ui/button";
import { FileText, Link2, ArrowUpRight, Plus, Check } from "lucide-react";
import "./WorkPanels.css";
import { Input } from "@/components/ui/input";
import {
  jobsFor,
  addContext,
  configureBuild,
  createArtifact,
  approveArtifact,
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
  const [label, setLabel] = useState("");
  const [url, setUrl] = useState("");
  const links = jobsFor(thread).context;
  return (
    <section className="work-panel-ui">
      <div className="wp-toolbar">
        <span>
          {links.length} {links.length === 1 ? "link" : "links"}
        </span>
        <Button size="sm" variant="outline" onClick={() => setAdding(!adding)}>
          {adding ? (
            "Cancel"
          ) : (
            <>
              <Plus size={14} /> Add link
            </>
          )}
        </Button>
      </div>
      {adding && (
        <form
          className="wp-form"
          onSubmit={(e) => {
            e.preventDefault();
            try {
              update(addContext(thread, label, url));
              setLabel("");
              setUrl("");
              setAdding(false);
              onError("");
            } catch (error) {
              onError((error as Error).message);
            }
          }}
        >
          <label>
            Name
            <Input
              autoFocus
              value={label}
              onChange={(e) => setLabel(e.target.value)}
              placeholder="Design file"
              maxLength={120}
              required
            />
          </label>
          <label>
            URL
            <Input
              type="url"
              value={url}
              onChange={(e) => setUrl(e.target.value)}
              placeholder="https://…"
              maxLength={2000}
              required
            />
          </label>
          <Button type="submit" size="sm">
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
      {!links.length && (
        <p className="wp-empty">
          Add a design, repository, or conversation to this thread.
        </p>
      )}
      <p className="wp-disclosure">
        Saved links only · platform access is not connected.
      </p>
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
      <p className="muted-note">
        This walkthrough uses interactive samples. It does not generate code or
        connect to your app.
      </p>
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
};
export function ThreadArtifacts({
  thread,
  update,
  onError,
  renderPin,
  selectedRecordId,
  onOpenRecord,
}: Props & {
  selectedRecordId?: string;
  onOpenRecord?: (id: string, updated?: Thread) => void;
  renderPin: (record: { id: string; title: string }) => ReactNode;
}) {
  const [creating, setCreating] = useState(false);
  const [title, setTitle] = useState("");
  const [body, setBody] = useState("");
  const [approver, setApprover] = useState("owner");
  const [actor, setActor] = useState("owner");
  const [selectedId, setSelectedId] = useState("");
  const jobs = jobsFor(thread);
  const documents: DocumentRecord[] = [
    ...jobs.artifacts,
    ...thread.records.artifacts,
  ];
  const selected =
    documents.find(
      (document) => document.id === (selectedRecordId || selectedId),
    ) || documents[0];
  const nameFor = (id?: string) =>
    thread.members.find((member: { id: string }) => member.id === id)?.name;
  return (
    <section className="work-panel-ui">
      <div className="wp-toolbar">
        <span>
          {documents.length} {documents.length === 1 ? "document" : "documents"}
        </span>
        <Button
          size="sm"
          variant="outline"
          onClick={() => setCreating(!creating)}
        >
          {creating ? (
            "Cancel"
          ) : (
            <>
              <Plus size={14} /> Create artifact
            </>
          )}
        </Button>
      </div>
      {creating && (
        <form
          className="wp-form"
          onSubmit={(e) => {
            e.preventDefault();
            try {
              const next = createArtifact(thread, title, body, approver);
              setSelectedId(jobsFor(next).artifacts.at(-1)!.id);
              update(next);
              onOpenRecord?.(jobsFor(next).artifacts.at(-1)!.id, next);
              setCreating(false);
              setTitle("");
              setBody("");
              onError("");
            } catch (error) {
              onError((error as Error).message);
            }
          }}
        >
          <label>
            Title
            <Input
              autoFocus
              value={title}
              onChange={(e) => setTitle(e.target.value)}
              placeholder="Pilot brief"
              maxLength={120}
              required
            />
          </label>
          <label>
            Content
            <textarea
              value={body}
              onChange={(e) => setBody(e.target.value)}
              maxLength={4000}
              rows={8}
              required
            />
          </label>
          <label>
            Approver
            <select
              value={approver}
              onChange={(e) => setApprover(e.target.value)}
            >
              {thread.members.map((member: { id: string; name: string }) => (
                <option key={member.id} value={member.id}>
                  {member.name}
                </option>
              ))}
            </select>
          </label>
          <Button type="submit" size="sm">
            Request approval
          </Button>
        </form>
      )}
      {selected ? (
        <div className="wp-documents">
          <nav className="wp-document-index" aria-label="Documents">
            {documents.map((document) => (
              <button
                type="button"
                key={document.id}
                aria-pressed={document.id === selected.id}
                onClick={() => {
                  setSelectedId(document.id);
                  onOpenRecord?.(document.id);
                }}
              >
                <FileText size={16} aria-hidden="true" />
                <span>
                  <strong>{document.title}</strong>
                  <small>
                    {document.status === "approved"
                      ? "Approved"
                      : document.status === "pending"
                        ? "Awaiting approval"
                        : document.producer}
                  </small>
                </span>
              </button>
            ))}
          </nav>
          <article className="wp-document-reader">
            <header className="wp-document-heading">
              <div>
                <h3>{selected.title}</h3>
                <span>
                  {selected.approverId
                    ? `Approver: ${nameFor(selected.approverId)}`
                    : selected.producer}
                </span>
              </div>
              {renderPin(selected)}
            </header>
            <div className="wp-document-body">
              {selected.body.split(/\n\s*\n/).map((paragraph, index) => (
                <p key={index}>{paragraph}</p>
              ))}
            </div>
            {selected.status && (
              <footer className="wp-document-review">
                {selected.status === "approved" ? (
                  <span className="wp-inline">
                    <Check size={15} /> Approved by{" "}
                    {nameFor(selected.approverId)}
                  </span>
                ) : (
                  <>
                    <label>
                      Review as
                      <select
                        value={actor}
                        onChange={(e) => setActor(e.target.value)}
                      >
                        {thread.members.map(
                          (member: { id: string; name: string }) => (
                            <option key={member.id} value={member.id}>
                              {member.name}
                            </option>
                          ),
                        )}
                      </select>
                    </label>
                    <Button
                      size="sm"
                      disabled={actor !== selected.approverId}
                      onClick={() => {
                        try {
                          update(approveArtifact(thread, selected.id, actor));
                          onError("");
                        } catch (error) {
                          onError((error as Error).message);
                        }
                      }}
                    >
                      Approve artifact
                    </Button>
                  </>
                )}
              </footer>
            )}
          </article>
        </div>
      ) : (
        <p className="wp-empty">
          Documents created during this thread will appear here.
        </p>
      )}
      <p className="wp-disclosure">
        Local walkthrough · approvals are simulated.
      </p>
    </section>
  );
}
export function ReleaseReview({
  thread,
  update,
  onError,
  openPrototype,
  pinControl,
}: Props & {
  openPrototype: () => void;
  pinControl: ReactNode;
}) {
  const [actor, setActor] = useState("owner");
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
  function apply(action: string) {
    try {
      update(transition(thread, action, actor));
      onError("");
    } catch (error) {
      onError((error as Error).message);
    }
  }
  return (
    <section className="work-panel-ui wp-release">
      <div className="wp-release-heading">
        <div>
          <h3>Version {thread.revision}</h3>
          <span>
            {released
              ? "Released in walkthrough"
              : pending
                ? "Awaiting approval"
                : "Ready to request review"}
          </span>
        </div>
        <div className="wp-inline">
          <Button size="sm" variant="outline" onClick={openPrototype}>
            Preview <ArrowUpRight size={14} />
          </Button>
          {pinControl}
        </div>
      </div>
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
      {!released && (
        <div className="wp-release-action">
          <label>
            Review as
            <select value={actor} onChange={(e) => setActor(e.target.value)}>
              {thread.members.map((member: { id: string; name: string }) => (
                <option key={member.id} value={member.id}>
                  {member.name}
                </option>
              ))}
            </select>
          </label>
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
      <section className="wp-release-section">
        <h4>
          Evidence <span>{evidence.length}</span>
        </h4>
        {evidence.length ? (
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
        ) : (
          <p className="wp-empty">No artifacts available for this version.</p>
        )}
      </section>
      <p className="wp-disclosure">
        Release simulation · no live environment is deployed.
      </p>
    </section>
  );
}
