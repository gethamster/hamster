import { useState } from "react";
import { ArrowLeft, ArrowUpRight, FileText, Check, Box } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Badge } from "@/components/ui/badge";
import { Preview } from "./Preview";
import { createThread, transition } from "./workflow.mjs";
type Thread = ReturnType<typeof createThread>;
export type Section =
  "Threads" | "Prototypes" | "Approvals" | "Releases" | "Artifacts";
export type RecordItem = {
  id: string;
  threadId: string;
  title: string;
  revision: number;
  at: string;
  kind?: string;
  producer?: string;
  body?: string;
  status?: string;
  artifactIds?: string[];
  prototypeId?: string;
  approvedBy?: string;
  previewKind?: string;
  feedback?: string;
  brief?: string;
};
const descriptions = {
  Prototypes: "Try the work before it ships.",
  Approvals: "Decisions tied to an exact version.",
  Releases: "What shipped, and the evidence behind it.",
  Artifacts: "The brief, decisions, and evidence carried through the work.",
};
export function RecordsView({
  section,
  items,
  openThread,
  update,
}: {
  section: Exclude<Section, "Threads">;
  items: Thread[];
  openThread: (id: string) => void;
  update: (t: Thread) => void;
}) {
  const [query, setQuery] = useState("");
  const [selected, setSelected] = useState<string | null>(null);
  const [actor, setActor] = useState("owner");
  const [previewOpen, setPreviewOpen] = useState(false);
  const [error, setError] = useState("");
  const key = section.toLowerCase() as
    "prototypes" | "approvals" | "releases" | "artifacts";
  const rows: RecordItem[] = items
    .flatMap((t) => t.records[key])
    .slice()
    .sort((a, b) => b.at.localeCompare(a.at) || b.id.localeCompare(a.id));
  const item = rows.find((r) => r.id === selected);
  const thread = item && items.find((t) => t.id === item.threadId);
  const visible = rows.filter((r) =>
    [
      r.title,
      r.threadId,
      r.producer,
      r.status,
      items.find((t) => t.id === r.threadId)?.title,
    ]
      .join(" ")
      .toLowerCase()
      .includes(query.toLowerCase()),
  );
  function approve() {
    if (!thread || !item) return;
    if (
      item.status !== "pending" ||
      item.revision !== thread.revision ||
      thread.phase !== "review"
    ) {
      setError(
        "This approval is no longer current. Review the latest revision.",
      );
      return;
    }
    try {
      update(transition(thread, "release", actor));
      setError("");
    } catch (e) {
      setError((e as Error).message);
    }
  }
  const linkedPreview =
    item &&
    thread?.records.prototypes.find(
      (p: RecordItem) => p.id === item.prototypeId,
    );
  if (previewOpen && linkedPreview && thread)
    return (
      <section className="records-page record-detail">
        <Button
          variant="ghost"
          size="sm"
          className="back-link"
          onClick={() => setPreviewOpen(false)}
        >
          <ArrowLeft size={14} />
          Back to {section === "Releases" ? "release" : "approval"}
        </Button>
        <div className="record-heading">
          <div>
            <p className="eyebrow">
              Reviewed prototype · v{linkedPreview.revision}
            </p>
            <h1>{linkedPreview.title}</h1>
          </div>
          <Badge variant="secondary">Demo</Badge>
        </div>
        <p className="list-description">
          The exact prototype attached to this{" "}
          {section === "Releases" ? "release" : "approval"}.
        </p>
        <Preview
          key={linkedPreview.id}
          thread={{ ...thread, ...linkedPreview }}
        />
        <p className="muted-note">
          Interactive sample · interactions reset when you leave this preview.
        </p>
      </section>
    );
  if (item && thread)
    return (
      <section className="records-page record-detail">
        <Button
          variant="ghost"
          size="sm"
          className="back-link"
          onClick={() => {
            setSelected(null);
            setError("");
          }}
        >
          <ArrowLeft size={14} />
          Back to {section.toLowerCase()}
        </Button>
        <div className="record-heading">
          <div>
            <p className="eyebrow">
              {section.slice(0, -1)} ·{" "}
              {item.revision ? `v${item.revision}` : "Agreed scope"}
            </p>
            <h1>{item.title}</h1>
          </div>
          <Badge variant="secondary">
            {item.status ||
              (section === "Releases" ? "Released in demo" : "Demo")}
          </Badge>
        </div>
        <Button
          variant="link"
          className="thread-origin"
          onClick={() => openThread(thread.id)}
        >
          {thread.title}
          <ArrowUpRight size={14} />
        </Button>
        {thread.records.migrated && (
          <p className="muted-note">
            Reconstructed from saved demo state. Earlier history and approval
            identity were not recorded.
          </p>
        )}
        {section === "Prototypes" ? (
          <>
            <Preview key={item.id} thread={{ ...thread, ...item }} />
            <p className="muted-note">
              Interactive sample · revision snapshot · interactions reset when
              you leave this preview.
            </p>
          </>
        ) : null}
        {section === "Artifacts" ? (
          <>
            <p className="muted-note">
              Produced by {item.producer} · {thread.id}
            </p>
            <div className="artifact-body">{item.body}</div>
          </>
        ) : null}
        {section === "Approvals" ? (
          <div className="record-summary">
            <h2>
              {item.status === "pending"
                ? "Ready for your review"
                : item.status === "approved"
                  ? "Version approved"
                  : "Replaced by a newer revision"}
            </h2>
            <p>
              Review prototype v{item.revision} and the attached scope and
              evidence before deciding.
            </p>
            {item.status === "approved" && (
              <p>
                Approved by{" "}
                {thread.members.find(
                  (m: { id: string; name: string }) => m.id === item.approvedBy,
                )?.name || item.approvedBy}
                .
              </p>
            )}
            {item.status === "pending" &&
              thread.revision === item.revision &&
              thread.phase === "review" && (
                <>
                  <label className="participant">
                    Review as
                    <select
                      aria-label="Review as"
                      value={actor}
                      onChange={(e) => setActor(e.target.value)}
                    >
                      {thread.members.map(
                        (m: { id: string; name: string; role: string }) => (
                          <option value={m.id} key={m.id}>
                            {m.name} · {m.role}
                          </option>
                        ),
                      )}
                    </select>
                  </label>
                  <Button onClick={approve}>Approve & simulate release</Button>
                  <p className="muted-note">
                    Demo decision only. Nothing is deployed.
                  </p>
                </>
              )}
          </div>
        ) : null}
        {section === "Releases" ? (
          <div className="record-summary">
            <h2>
              <Check size={17} />
              Released v{item.revision} to Demo
            </h2>
            <p>
              This record preserves the approved prototype and supporting
              artifacts for this version. No live deployment occurred.
            </p>
            <dl className="release-facts">
              <div>
                <dt>Origin</dt>
                <dd>{thread.id}</dd>
              </div>
              <div>
                <dt>Recorded</dt>
                <dd>{new Date(item.at).toLocaleString()}</dd>
              </div>
              <div>
                <dt>Version</dt>
                <dd>v{item.revision} · fixed snapshot</dd>
              </div>
            </dl>
          </div>
        ) : null}
        {linkedPreview && (
          <Button variant="outline" onClick={() => setPreviewOpen(true)}>
            Open reviewed prototype · v{linkedPreview.revision}
            <ArrowUpRight size={14} />
          </Button>
        )}
        {item.artifactIds && (
          <>
            <h2 className="section-caption">
              Artifacts carried with this version
            </h2>
            <ArtifactStack thread={thread} ids={item.artifactIds} />
          </>
        )}
        {error && <p role="alert">{error}</p>}
      </section>
    );
  return (
    <section className="records-page">
      <div className="list-heading">
        <h1>{section}</h1>
        <span>{rows.length}</span>
      </div>
      <p className="list-description">{descriptions[section]}</p>
      <Input
        className="records-search"
        aria-label={`Search ${section.toLowerCase()}`}
        placeholder={`Search ${section.toLowerCase()}…`}
        value={query}
        onChange={(e) => setQuery(e.target.value)}
      />
      <div className="resource-list">
        {visible.map((r) => {
          const t = items.find((t) => t.id === r.threadId)!;
          return (
            <button
              key={r.id}
              className="resource-row"
              onClick={() => {
                setSelected(r.id);
                setActor("owner");
              }}
            >
              <span className="resource-icon">
                {section === "Artifacts" ? (
                  <FileText size={18} />
                ) : (
                  <Box size={18} />
                )}
              </span>
              <span className="resource-main">
                <strong>{r.title}</strong>
                <span>
                  {section === "Artifacts" ? `${r.producer} · ` : ""}
                  {t.title === r.title ? t.id : t.title}
                </span>
              </span>
              <span className="resource-meta">
                <span>{r.revision ? `v${r.revision}` : "Scope"}</span>
                <Badge variant="secondary">
                  {r.status || (section === "Releases" ? "Released" : "Demo")}
                </Badge>
              </span>
              <ArrowUpRight size={15} />
            </button>
          );
        })}
        {!visible.length && (
          <div className="empty-list">
            {rows.length
              ? "No matching records."
              : "Records appear here as you move a thread through discovery, delivery, and release."}
          </div>
        )}
      </div>
      <p className="muted-note records-footnote">
        Simulated workspace · all records saved in this browser
      </p>
    </section>
  );
}
export function ArtifactStack({
  thread,
  ids,
}: {
  thread: Thread;
  ids?: string[];
}) {
  return (
    <div className="artifact-stack">
      {thread.records.artifacts
        .filter((a: RecordItem) => !ids || ids.includes(a.id))
        .map((a: RecordItem) => (
          <details key={a.id}>
            <summary>
              <FileText size={16} />
              <strong>{a.title}</strong>
              <span>
                {a.producer} · {a.revision ? `v${a.revision}` : "Scope"}
              </span>
            </summary>
            <div className="artifact-body">{a.body}</div>
          </details>
        ))}
    </div>
  );
}
export function Journey({ thread }: { thread: Thread }) {
  return (
    <section className="journey">
      <p className="list-description">
        The work and evidence carried from an idea to a release.
      </p>
      {thread.records.migrated && (
        <p className="muted-note">
          Reconstructed from saved demo state; earlier events are unavailable.
        </p>
      )}
      <ol className="journey-events">
        <li>
          <span className="journey-dot" />
          <div>
            <strong>Thread started</strong>
            <p>{thread.title}</p>
          </div>
        </li>
        {thread.records.events.map(
          (e: { title: string; at: string }, i: number) => (
            <li key={i}>
              <span className="journey-dot" />
              <div>
                <strong>{e.title}</strong>
                <p>{new Date(e.at).toLocaleString()} · demo</p>
              </div>
            </li>
          ),
        )}
      </ol>
      <h2 className="section-caption">Artifacts</h2>
      {thread.records.artifacts.length ? (
        <ArtifactStack thread={thread} />
      ) : (
        <p className="muted-note">
          Agree on a brief to create the first artifacts.
        </p>
      )}
    </section>
  );
}
