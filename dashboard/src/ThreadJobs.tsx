import { useState } from "react";
import { Button } from "@/components/ui/button";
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
export function ContextPanel({ thread, update, onError }: Props) {
  const [label, setLabel] = useState(""),
    [url, setUrl] = useState("");
  return (
    <section className="job-form">
      <p>Bring a design, branch, prototype, or document into the discussion.</p>
      <ul className="plain-items">
        {jobsFor(thread).context.map(
          (c: { id: string; label: string; url: string }) => (
            <li key={c.id}>
              <a href={c.url} target="_blank" rel="noreferrer">
                {c.label}
              </a>
              <span>{new URL(c.url).hostname}</span>
            </li>
          ),
        )}
      </ul>
      <form
        onSubmit={(e) => {
          e.preventDefault();
          try {
            update(addContext(thread, label, url));
            setLabel("");
            setUrl("");
            onError("");
          } catch (e) {
            onError((e as Error).message);
          }
        }}
      >
        <label>
          Name
          <Input
            value={label}
            onChange={(e) => setLabel(e.target.value)}
            placeholder="Onboarding design"
            maxLength={120}
            required
          />
        </label>
        <label>
          Link
          <Input
            type="url"
            value={url}
            onChange={(e) => setUrl(e.target.value)}
            placeholder="https://figma.com/…"
            maxLength={2000}
            required
          />
        </label>
        <Button type="submit">Add to thread</Button>
      </form>
      <p className="muted-note">
        Links are saved as context. Connected platform access is not active in
        this prototype.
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
          <p className="muted-note">
            Optional source context. Work and review stay here.
          </p>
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
export function ThreadArtifacts({ thread, update, onError }: Props) {
  const [creating, setCreating] = useState(false),
    [title, setTitle] = useState(""),
    [body, setBody] = useState(""),
    [approver, setApprover] = useState("owner"),
    [actor, setActor] = useState("owner");
  const jobs = jobsFor(thread);
  return (
    <section className="job-form">
      <div className="section-actions">
        <p>Decisions and work carried through this thread.</p>
        <Button
          size="sm"
          variant="outline"
          onClick={() => setCreating(!creating)}
        >
          {creating ? "Cancel" : "Create artifact"}
        </Button>
      </div>
      {creating && (
        <form
          onSubmit={(e) => {
            e.preventDefault();
            try {
              update(createArtifact(thread, title, body, approver));
              setCreating(false);
              setTitle("");
              setBody("");
              onError("");
            } catch (e) {
              onError((e as Error).message);
            }
          }}
        >
          <label>
            Title
            <Input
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
              required
            />
          </label>
          <label>
            Ask for approval
            <select
              value={approver}
              onChange={(e) => setApprover(e.target.value)}
            >
              {thread.members.map((m: { id: string; name: string }) => (
                <option key={m.id} value={m.id}>
                  {m.name}
                </option>
              ))}
            </select>
          </label>
          <Button type="submit">Request approval</Button>
        </form>
      )}
      {jobs.artifacts.length > 0 && (
        <label className="participant">
          Review as
          <select value={actor} onChange={(e) => setActor(e.target.value)}>
            {thread.members.map((m: { id: string; name: string }) => (
              <option key={m.id} value={m.id}>
                {m.name}
              </option>
            ))}
          </select>
        </label>
      )}
      <div className="artifact-documents">
        {jobs.artifacts.map(
          (a: {
            id: string;
            title: string;
            body: string;
            status: string;
            approverId: string;
          }) => (
            <details key={a.id}>
              <summary>
                {a.title}
                <span>
                  {a.status === "approved" ? "Approved" : "Awaiting approval"}
                </span>
              </summary>
              <p className="brief-copy">{a.body}</p>
              <p className="muted-note">
                Approver:{" "}
                {
                  thread.members.find(
                    (m: { id: string }) => m.id === a.approverId,
                  )?.name
                }
              </p>
              {a.status === "pending" && (
                <Button
                  size="sm"
                  disabled={actor !== a.approverId}
                  onClick={() => {
                    try {
                      update(approveArtifact(thread, a.id, actor));
                      onError("");
                    } catch (e) {
                      onError((e as Error).message);
                    }
                  }}
                >
                  Approve artifact
                </Button>
              )}
            </details>
          ),
        )}
        {thread.records.artifacts.map(
          (a: {
            id: string;
            title: string;
            body: string;
            producer: string;
          }) => (
            <details key={a.id}>
              <summary>
                {a.title}
                <span>{a.producer}</span>
              </summary>
              <p className="brief-copy">{a.body}</p>
            </details>
          ),
        )}
        {!jobs.artifacts.length && !thread.records.artifacts.length && (
          <p className="empty-copy">
            Create a brief, plan, or decision for review. Building a prototype
            also saves its brief and delivery artifacts here.
          </p>
        )}
      </div>
    </section>
  );
}
export function ReleaseReview({
  thread,
  update,
  onError,
  openPrototype,
}: Props & { openPrototype: () => void }) {
  const [actor, setActor] = useState("owner");
  const jobs = jobsFor(thread),
    pending = thread.records.approvals.some(
      (a: { status: string; revision: number }) =>
        a.status === "pending" && a.revision === thread.revision,
    );
  const reviewers = thread.members.filter(
    (m: { role: string }) => m.role === "reviewer",
  );
  const allowed = jobs.secondApprover
    ? ["owner", jobs.secondApprover].includes(actor) &&
      !jobs.signoffs.some((v: { actor: string }) => v.actor === actor)
    : reviewers.length
      ? reviewers.some((m: { id: string }) => m.id === actor)
      : actor === "owner";
  function apply(action: string) {
    try {
      update(transition(thread, action, actor));
      onError("");
    } catch (e) {
      onError((e as Error).message);
    }
  }
  return (
    <section className="job-form">
      <div className="section-actions">
        <p>
          Version {thread.revision}
          {thread.phase === "released" ? " · Released" : ""}
        </p>
        <Button size="sm" variant="outline" onClick={openPrototype}>
          Preview
        </Button>
      </div>
      {thread.phase === "released" ? (
        <p>Approved and released in this walkthrough.</p>
      ) : (
        <>
          <p>Review the prototype before approving this version for release.</p>
          <label>
            Second approver
            <select
              value={jobs.secondApprover}
              disabled={jobs.signoffs.length > 0}
              onChange={(e) => {
                try {
                  update(setSecondApprover(thread, e.target.value));
                  onError("");
                } catch (e) {
                  onError((e as Error).message);
                }
              }}
            >
              <option value="">No second approval required</option>
              {thread.members
                .filter((m: { id: string }) => m.id !== "owner")
                .map((m: { id: string; name: string }) => (
                  <option key={m.id} value={m.id}>
                    {m.name}
                  </option>
                ))}
            </select>
          </label>
          {thread.members.length === 1 && (
            <p className="muted-note">
              Add someone to the thread to request a second approval.
            </p>
          )}
          {jobs.secondApprover && (
            <ul className="plain-items">
              {["owner", jobs.secondApprover].map((id) => (
                <li key={id}>
                  <span>
                    {
                      thread.members.find((m: { id: string }) => m.id === id)
                        ?.name
                    }
                  </span>
                  <span>
                    {jobs.signoffs.some(
                      (v: { actor: string }) => v.actor === id,
                    )
                      ? "Approved"
                      : "Awaiting approval"}
                  </span>
                </li>
              ))}
            </ul>
          )}
          <label>
            Review as
            <select value={actor} onChange={(e) => setActor(e.target.value)}>
              {thread.members.map((m: { id: string; name: string }) => (
                <option key={m.id} value={m.id}>
                  {m.name}
                </option>
              ))}
            </select>
          </label>
          <Button
            disabled={pending && !allowed}
            onClick={() => apply(pending ? "release" : "review")}
          >
            {pending
              ? jobs.signoffs.some((v: { actor: string }) => v.actor === actor)
                ? "Approval recorded"
                : jobs.secondApprover
                  ? "Approve this version"
                  : "Approve & release"
              : "Request release approval"}
          </Button>
        </>
      )}
      <p className="muted-note">
        Release simulation only. No live environment is deployed.
      </p>
    </section>
  );
}
