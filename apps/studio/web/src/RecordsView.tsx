import { lifecycleFor } from "./lifecycle.mjs";
import { FileText, MessageCircle, CheckCheck, Rocket, AppWindow, Activity } from "lucide-react";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { ArtifactMessageLinks } from "./components/ArtifactMessageLinks";
import { historyTimeline, formatHistoryDate } from "./history-timeline.mjs";
import { ListPanel } from "./components/ListPanel";
import { usePageScrollReset } from "./components/PageShell";
import { PinButton, type PinTarget } from "./PinButton";
import { pinKey } from "./pins.mjs";
import { useState } from "react";
import { Button } from "@/components/ui/button";
import { PageHeader } from "./components/PageHeader";
import { SearchInput } from "./components/SearchInput";
import { Preview } from "./Preview";
import { createThread, transition } from "./workflow.mjs";
import { jobsFor, approveArtifact } from "./jobs.mjs";
import { currentUserId, canCurrentUserApproveRelease } from "./approval-identity.mjs";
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
  onSelect,
}: {
  section: Exclude<Section, "Threads">;
  items: Thread[];
  openThread: (id: string) => void;
  update: (t: Thread) => void;
  initialTarget: PinTarget | null;
  pins: PinTarget[];
  togglePin: (target: PinTarget) => void;
  onSelect: (target: PinTarget | null) => void;
}) {
  const [query, setQuery] = useState("");
  const [selected, setSelected] = useState<string | null>(
    initialTarget?.id || null,
  );
  const [selectedThread, setSelectedThread] = useState<string | null>(
    initialTarget?.threadId || null,
  );
  const [previewOpen, setPreviewOpen] = useState(false);
  usePageScrollReset(previewOpen);
  const [error, setError] = useState("");
  const key = section.toLowerCase() as
    "prototypes" | "approvals" | "releases" | "artifacts";
  const rows: RecordItem[] = items
    .flatMap((t) => [
      ...t.records[key].filter((record: RecordItem) => section !== "Artifacts" || !jobsFor(t).artifacts.some((a: RecordItem) => a.id === record.id)),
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
        update(approveArtifact(thread, item.id, currentUserId));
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
      update(transition(thread, "release", currentUserId));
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
        <PageHeader
          title={linkedPreview.title}
          actions={
            <>
              <span className="record-version">v{linkedPreview.revision}</span>
              <Button
                variant="ghost"
                size="sm"
                onClick={() => setPreviewOpen(false)}
              >
                Close preview
              </Button>
            </>
          }
        />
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
        <PageHeader
          title={item.title}
          actions={
            <>
              <span className="record-version">
                {item.revision ? `v${item.revision}` : item.producer}
              </span>
              <Button
                variant="ghost"
                size="sm"
                onClick={() => {
                  setSelected(null);
                  setSelectedThread(null);
                  onSelect(null);
                  setError("");
                }}
              >
                {section}
              </Button>
              {target && (
                <PinButton
                  pinned={pins.some((p) => pinKey(p) === pinKey(target))}
                  onClick={() => togglePin(target)}
                />
              )}
            </>
          }
        />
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
                ? "Awaiting approval"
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
                  {(item.customArtifact ? item.approverId === currentUserId : canCurrentUserApproveRelease(thread)) ? (
                    <Button onClick={approve}>
                      {item.customArtifact ? "Approve artifact" : "Approve release"}
                    </Button>
                  ) : (
                    <p>Waiting for {thread.members.filter((member: { id: string; name: string; role: string }) =>
                      item.customArtifact ? member.id === item.approverId
                        : jobsFor(thread).secondApprover ? member.id === jobsFor(thread).secondApprover
                        : member.role === "reviewer"
                    ).map((member: { name: string }) => member.name).join(" or ")}</p>
                  )}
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
    <ListPanel className="records-page"
        title={section}
        count={rows.length}
        actions={
          <SearchInput
            label={`Search ${section.toLowerCase()}`}
            placeholder={`Search ${section.toLowerCase()}…`}
            value={query}
            onChange={setQuery}
          />
        }
      >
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
    </ListPanel>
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
export function Journey({ thread, onOpenArtifact }: {
  thread: Thread;
  onOpenArtifact: (id: string) => void;
}) {
  const events = historyTimeline(thread.records.events, thread.records.artifacts, jobsFor(thread).artifacts, { approvals: thread.records.approvals, signoffs: jobsFor(thread).signoffs, members: thread.members, lifecycleEvents: lifecycleFor(thread)?.events ?? [] });
  return (
    <section className="journey">
      <PanelContentHeader title="History" />
      <ol className="journey-events">
        {events.map(event => {
          const Icon = event.id.startsWith("artifact:") || event.files.length ? FileText
            : /approv/i.test(event.title) ? CheckCheck
            : /releas/i.test(event.title) ? Rocket
            : /prototype/i.test(event.title) ? AppWindow : Activity;
          return (
          <li key={event.id}>
            <time className="journey-date" dateTime={event.at}>{formatHistoryDate(event.at)}</time>
            <span className="journey-marker"><Icon size={16} aria-hidden="true" /></span>
            <div className="journey-event-content">
              <div className="journey-event-heading">
                {event.id.startsWith("artifact:") ? (
                  <Button variant="ghost" size="sm" className="journey-artifact-title" onClick={() => onOpenArtifact(event.files[0].id)}>{event.title}</Button>
                ) : <strong>{event.title}</strong>}
              </div>
              {!event.id.startsWith("artifact:") && <ArtifactMessageLinks files={event.files} onOpen={onOpenArtifact} />}
            </div>
          </li>
        );})}
        <li>
          <span className="journey-date" />
          <span className="journey-marker"><MessageCircle size={16} aria-hidden="true" /></span>
          <div>
            <div className="journey-event-heading"><strong>Thread started</strong></div>
            <p>{thread.title}</p>
          </div>
        </li>
      </ol>
    </section>
  );
}
