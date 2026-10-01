import { PinButton, type PinTarget } from "./PinButton";
import { pinKey } from "./pins.mjs";
import { useState } from "react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Preview } from "./Preview";
import { createThread, transition } from "./workflow.mjs";
import { jobsFor, approveArtifact } from "./jobs.mjs";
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
  customArtifact?: boolean;
  approverId?: string;
};
export function RecordsView({
  section,
  items,
  openThread,
  update,
  initialTarget,
  pins,
  togglePin,
  backToThreads,
  onSelect,
}: {
  section: Exclude<Section, "Threads">;
  items: Thread[];
  openThread: (id: string) => void;
  update: (t: Thread) => void;
  initialTarget: PinTarget | null;
  pins: PinTarget[];
  togglePin: (target: PinTarget) => void;
  backToThreads: () => void;
  onSelect: (target: PinTarget | null) => void;
}) {
  const [query, setQuery] = useState("");
  const [selected, setSelected] = useState<string | null>(
    initialTarget?.id || null,
  );
  const [selectedThread, setSelectedThread] = useState<string | null>(
    initialTarget?.threadId || null,
  );
  const [actor, setActor] = useState("owner");
  const [previewOpen, setPreviewOpen] = useState(false);
  const [error, setError] = useState("");
  const key = section.toLowerCase() as
    "prototypes" | "approvals" | "releases" | "artifacts";
  const rows: RecordItem[] = items
    .flatMap((t) => [
      ...t.records[key],
      ...(["Artifacts", "Approvals"].includes(section)
        ? jobsFor(t).artifacts.map((artifact: RecordItem) => ({
            ...artifact,
            threadId: t.id,
            revision: 0,
            customArtifact: true,
          }))
        : []),
    ])
    .slice()
    .sort((a, b) => b.at.localeCompare(a.at) || b.id.localeCompare(a.id));
  const item = rows.find(
    (r) => r.id === selected && r.threadId === selectedThread,
  );
  const target: PinTarget | null = item
    ? {
        section,
        threadId: item.threadId,
        id: item.id,
        title: `${item.title}${item.revision ? ` · v${item.revision}` : ""} · ${section === "Artifacts" ? "Artifact" : section.slice(0, -1)}`,
      }
    : null;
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
    if (item.customArtifact) {
      try {
        update(approveArtifact(thread, item.id, actor));
        setError("");
      } catch (e) {
        setError((e as Error).message);
      }
      return;
    }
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
          Back to {section === "Releases" ? "release" : "approval"}
        </Button>
        <div className="record-heading">
          <div>
            <h1>{linkedPreview.title}</h1>
          </div>
          <span className="record-version">v{linkedPreview.revision}</span>
        </div>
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
            setSelectedThread(null);
            onSelect(null);
            setError("");
          }}
        >
          Back to {section.toLowerCase()}
        </Button>
        <div className="record-heading">
          <div>
            <h1>{item.title}</h1>
          </div>
          {target && (
            <PinButton
              pinned={pins.some((p) => pinKey(p) === pinKey(target))}
              onClick={() => togglePin(target)}
            />
          )}
          <span className="record-version">
            {item.revision ? `v${item.revision}` : item.producer}
          </span>
        </div>
        <Button
          variant="link"
          className="thread-origin"
          onClick={() => openThread(thread.id)}
        >
          Open thread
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
            {item.producer && <p className="muted-note">{item.producer}</p>}
            <div className="artifact-body">{item.body}</div>
          </>
        ) : null}
        {section === "Approvals" ? (
          <div className="record-summary">
            {item.customArtifact && (
              <div className="artifact-body">{item.body}</div>
            )}
            <h2>
              {item.status === "pending"
                ? "Ready for your review"
                : item.status === "approved"
                  ? item.customArtifact
                    ? "Artifact approved"
                    : "Version approved"
                  : "Replaced by a newer revision"}
            </h2>
            {item.status === "approved" && (
              <p>
                Approved by{" "}
                {thread.members.find(
                  (m: { id: string; name: string }) =>
                    m.id ===
                    (item.customArtifact ? item.approverId : item.approvedBy),
                )?.name || item.approvedBy}
                .
              </p>
            )}
            {!item.customArtifact &&
              item.status === "pending" &&
              jobsFor(thread).secondApprover && (
                <p>{jobsFor(thread).signoffs.length} of 2 approvals received</p>
              )}
            {item.status === "pending" &&
              (item.customArtifact ||
                (thread.revision === item.revision &&
                  thread.phase === "review")) && (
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
                  <Button onClick={approve}>
                    {item.customArtifact
                      ? "Approve artifact"
                      : "Approve release"}
                  </Button>
                </>
              )}
          </div>
        ) : null}
        {section === "Releases" ? (
          <div className="record-summary">
            <h2>Released v{item.revision} to Demo</h2>
            <p>Simulated release · nothing deployed</p>
            <dl className="release-facts">
              <div>
                <dt>Recorded</dt>
                <dd>{new Date(item.at).toLocaleString()}</dd>
              </div>
            </dl>
          </div>
        ) : null}
        {linkedPreview && (
          <Button variant="outline" onClick={() => setPreviewOpen(true)}>
            View prototype
          </Button>
        )}
        {item.artifactIds && (
          <>
            <h2 className="section-caption">Artifacts</h2>
            <ArtifactStack thread={thread} ids={item.artifactIds} />
          </>
        )}
        {error && <p role="alert">{error}</p>}
      </section>
    );
  return (
    <section className="records-page">
      <Button
        variant="ghost"
        size="sm"
        className="back-link"
        onClick={backToThreads}
      >
        Threads
      </Button>
      <div className="list-heading compact-list-heading">
        <h1>{section}</h1>
        <span>{rows.length}</span>
        <Input
          className="records-search"
          aria-label={`Search ${section.toLowerCase()}`}
          placeholder={`Search ${section.toLowerCase()}…`}
          value={query}
          onChange={(e) => setQuery(e.target.value)}
        />
      </div>
      <div className="resource-list">
        {visible.map((r) => {
          const t = items.find((t) => t.id === r.threadId)!;
          return (
            <button
              key={`${r.threadId}:${r.id}`}
              className="resource-row"
              onClick={() => {
                setSelected(r.id);
                setSelectedThread(r.threadId);
                onSelect({
                  section,
                  threadId: r.threadId,
                  id: r.id,
                  title: r.title,
                });
                setActor("owner");
              }}
            >
              <span className="resource-main">
                <strong>{r.title}</strong>
                <span>
                  {section === "Artifacts" && r.producer
                    ? `${r.producer} · `
                    : ""}
                  {t.title === r.title
                    ? new Date(r.at).toLocaleDateString(undefined, {
                        month: "short",
                        day: "numeric",
                      })
                    : t.title}
                </span>
              </span>
              <span className="resource-meta">
                <span>{r.revision ? `v${r.revision}` : ""}</span>
                <span>
                  {r.status || (section === "Releases" ? "Released" : "")}
                </span>
              </span>
            </button>
          );
        })}
        {!visible.length && (
          <div className="empty-list">
            {rows.length
              ? "No matching records."
              : `No ${section.toLowerCase()} yet.`}
          </div>
        )}
      </div>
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
                <p>{new Date(e.at).toLocaleString()}</p>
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
