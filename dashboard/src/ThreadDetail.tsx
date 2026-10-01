import { Journey } from "./RecordsView";
import { useEffect, useRef, useState } from "react";
import {
  ArrowLeft,
  ArrowUp,
  ArrowUpRight,
  Check,
  Copy,
  Layers2,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { createThread, addMember, transition } from "./workflow.mjs";
import { Preview } from "./Preview";
import {
  mentionQuery,
  matchingMembers,
  insertMention,
  mentionSegments,
} from "./mentions.mjs";
type Thread = ReturnType<typeof createThread>;
type View =
  | "conversation"
  | "brief"
  | "prototype"
  | "release"
  | "handoff"
  | "people"
  | "journey";

export function Detail({
  thread,
  update,
  back,
}: {
  thread: Thread;
  update: (t: Thread) => void;
  back: () => void;
}) {
  const [view, setView] = useState<View>("conversation");
  const [actor, setActor] = useState("owner");
  const [draft, setDraft] = useState("");
  const composer = useRef<HTMLTextAreaElement>(null);
  const [cursor, setCursor] = useState(0);
  const [mentionIndex, setMentionIndex] = useState(0);
  const [mentionDismissed, setMentionDismissed] = useState(false);
  const pendingMention = useRef<ReturnType<typeof mentionQuery>>(null);
  const pendingCaret = useRef<number | null>(null);
  const query = mentionQuery(draft, cursor);
  const matches = query ? matchingMembers(thread.members, query.query) : [];
  const mentionOpen = !!query && !mentionDismissed;
  const activeMention = Math.min(mentionIndex, matches.length);
  function chooseMention(index: number) {
    if (index === matches.length) {
      pendingMention.current = query;
      setMentionDismissed(true);
      navigate("people");
      return;
    }
    if (!query) return;
    const next = insertMention(draft, query, matches[index].name);
    if (next.text.length > 4000) {
      setError("The message is too long to add this mention.");
      return;
    }
    setDraft(next.text);
    setCursor(next.cursor);
    setMentionDismissed(true);
    requestAnimationFrame(() => {
      composer.current?.focus();
      composer.current?.setSelectionRange(next.cursor, next.cursor);
    });
  }
  const [error, setError] = useState("");
  const [copied, setCopied] = useState("");
  const [memberName, setMemberName] = useState("");
  const [reviewer, setReviewer] = useState(false);
  const [destination, setDestination] = useState("ChatGPT");
  const heading = useRef<HTMLHeadingElement>(null);
  useEffect(() => {
    if (view === "conversation" && pendingCaret.current !== null) {
      composer.current?.focus();
      composer.current?.setSelectionRange(
        pendingCaret.current,
        pendingCaret.current,
      );
      pendingCaret.current = null;
    } else heading.current?.focus();
  }, [view]);
  function navigate(next: View) {
    if (next === "conversation") {
      setActor("owner");
      if (pendingMention.current) {
        pendingMention.current = null;
        setMentionDismissed(false);
      }
    }
    setError("");
    setView(next);
  }
  function act(action: string, next?: View) {
    try {
      update(transition(thread, action, actor, draft));
      if (action === "message") setDraft("");
      setError("");
      if (next) setView(next);
    } catch (e) {
      setError((e as Error).message);
    }
  }
  const canMessage = ["discovery", "prototype", "review"].includes(
    thread.phase,
  );
  const context = `Continue thread ${thread.id}: ${thread.title}\nPeople: ${thread.members.map((member: { name: string }) => member.name).join(", ")}\nBrief: ${thread.brief}\nCurrent step: ${thread.stage}\nRevision: ${thread.revision}\nLatest feedback: ${thread.feedback || "None"}\nThis is copied context from a local UX demo, not a connected thread. Responses must be manually added back to System.`;
  const titles = {
    conversation: thread.title,
    brief: "The brief",
    prototype: "Prototype",
    release:
      thread.phase === "released" ? "Released version" : "Review release",
    handoff: "Continue in your assistant",
    people: "People",
    journey: "Journey & artifacts",
  };
  async function copy() {
    try {
      await navigator.clipboard.writeText(context);
      setCopied(`Context copied for ${destination}. Paste it into your chat.`);
    } catch {
      setCopied("Clipboard unavailable. Select and copy the context below.");
    }
  }
  const releaseReviewer = thread.members.find(
    (member: { role: string }) => member.role === "reviewer",
  );
  const approver =
    releaseReviewer ||
    thread.members.find((member: { role: string }) => member.role === "owner");
  function invite() {
    try {
      const updated = addMember(
        thread,
        memberName,
        reviewer ? "reviewer" : "member",
      );
      const added = updated.members[updated.members.length - 1];
      const insertion = pendingMention.current
        ? insertMention(draft, pendingMention.current, added.name)
        : null;
      if (insertion && insertion.text.length > 4000) {
        throw new Error(
          "The message is too long to add this mention. Return to the conversation and shorten it first.",
        );
      }
      update(updated);
      if (insertion) {
        setDraft(insertion.text);
        setCursor(insertion.cursor);
        pendingCaret.current = insertion.cursor;
        navigate("conversation");
        setMentionDismissed(true);
      }
      setMemberName("");
      setReviewer(false);
      setError("");
    } catch (e) {
      setError((e as Error).message);
    }
  }
  function openArtifact() {
    if (thread.phase === "building") act("complete", "prototype");
    else
      navigate(
        thread.phase === "discovery"
          ? "brief"
          : thread.phase === "prototype"
            ? "prototype"
            : "release",
      );
  }
  return (
    <article className="thread-detail flow-detail">
      <Button
        variant="ghost"
        size="sm"
        className="back-link"
        onClick={
          view === "conversation" ? back : () => navigate("conversation")
        }
      >
        <ArrowLeft size={14} /> Back to{" "}
        {view === "conversation" ? "threads" : "conversation"}
      </Button>
      <div className="focus-heading">
        <h1 ref={heading} tabIndex={-1}>
          {titles[view]}
        </h1>
        <p>
          {view === "conversation"
            ? `${thread.project} · ${thread.stage}`
            : thread.title}
        </p>
      </div>
      {view === "conversation" && (
        <>
          <div className="next-step">
            <Button variant="outline" size="sm" onClick={openArtifact}>
              {thread.phase === "discovery"
                ? "Review brief"
                : thread.phase === "building"
                  ? "Open sample prototype"
                  : thread.phase === "prototype"
                    ? "Open prototype"
                    : thread.phase === "review"
                      ? "Review release"
                      : "View released version"}
              <ArrowUpRight size={14} />
            </Button>
            <div className="quiet-actions">
              <Button
                variant="ghost"
                size="sm"
                onClick={() => navigate("journey")}
              >
                Journey & artifacts
              </Button>
              <Button
                variant="ghost"
                size="sm"
                onClick={() => navigate("people")}
              >
                People
                {thread.members.length > 1 ? ` · ${thread.members.length}` : ""}
              </Button>
              <Button
                variant="ghost"
                size="sm"
                onClick={() => navigate("handoff")}
              >
                Continue in assistant
              </Button>
            </div>
          </div>
          <section className="conversation" aria-label="Conversation">
            <div className="messages">
              {thread.messages.map(
                (m: { author: string; text: string }, index: number) => (
                  <div
                    className={`message ${m.author === "You" ? "from-you" : ""}`}
                    key={index}
                  >
                    <div className="message-author">
                      <span className="avatar">
                        {m.author === "You" ? (
                          "Y"
                        ) : m.author.startsWith("Sam") ? (
                          "S"
                        ) : (
                          <Layers2 size={12} />
                        )}
                      </span>
                      {m.author}
                    </div>
                    <p>
                      {mentionSegments(m.text, thread.members).map(
                        (
                          part: { text: string; mention: boolean },
                          partIndex: number,
                        ) =>
                          part.mention ? (
                            <span className="member-mention" key={partIndex}>
                              {part.text}
                            </span>
                          ) : (
                            part.text
                          ),
                      )}
                    </p>
                  </div>
                ),
              )}
            </div>
            {canMessage && (
              <form
                className="composer"
                onSubmit={(event) => {
                  event.preventDefault();
                  act("message");
                }}
              >
                <textarea
                  ref={composer}
                  role="combobox"
                  aria-expanded={mentionOpen}
                  aria-autocomplete="list"
                  aria-controls={mentionOpen ? "mention-options" : undefined}
                  aria-activedescendant={
                    mentionOpen ? `mention-option-${activeMention}` : undefined
                  }
                  aria-label="Message the thread"
                  placeholder={
                    thread.phase === "discovery"
                      ? "What should we build?"
                      : "What would you change?"
                  }
                  maxLength={4000}
                  value={draft}
                  onChange={(event) => {
                    setDraft(event.target.value);
                    setCursor(event.target.selectionStart);
                    setMentionIndex(0);
                    const nextQuery = mentionQuery(
                      event.target.value,
                      event.target.selectionStart,
                    );
                    setMentionDismissed(
                      mentionDismissed && query?.start === nextQuery?.start,
                    );
                  }}
                  onSelect={(event) =>
                    setCursor(event.currentTarget.selectionStart)
                  }
                  onKeyDown={(event) => {
                    if (!mentionOpen) return;
                    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
                      event.preventDefault();
                      setMentionIndex(
                        (activeMention +
                          (event.key === "ArrowDown" ? 1 : matches.length)) %
                          (matches.length + 1),
                      );
                    } else if (
                      event.key === "Enter" &&
                      !event.nativeEvent.isComposing
                    ) {
                      event.preventDefault();
                      chooseMention(activeMention);
                    } else if (event.key === "Escape") {
                      event.preventDefault();
                      setMentionDismissed(true);
                    }
                  }}
                />
                {mentionOpen && (
                  <div
                    className="mention-picker"
                    id="mention-options"
                    role="listbox"
                    aria-label="Mention a person"
                  >
                    {matches.map(
                      (
                        member: { id: string; name: string; role: string },
                        index: number,
                      ) => (
                        <button
                          type="button"
                          role="option"
                          aria-selected={activeMention === index}
                          id={`mention-option-${index}`}
                          key={member.id}
                          onMouseDown={(event) => event.preventDefault()}
                          onClick={() => chooseMention(index)}
                        >
                          <span>{member.name}</span>
                          <small>{member.role}</small>
                        </button>
                      ),
                    )}
                    {!matches.length && <p>No matching people</p>}
                    <button
                      type="button"
                      role="option"
                      aria-selected={activeMention === matches.length}
                      id={`mention-option-${matches.length}`}
                      onMouseDown={(event) => event.preventDefault()}
                      onClick={() => chooseMention(matches.length)}
                    >
                      Add someone…
                    </button>
                  </div>
                )}
                <div>
                  <span>
                    {thread.members.length > 1 ? "Shared thread" : "Only you"} ·
                    type @ to mention · demo replies
                  </span>
                  <Button
                    size="icon"
                    type="submit"
                    aria-label="Send message"
                    disabled={!draft.trim()}
                  >
                    <ArrowUp size={15} />
                  </Button>
                </div>
              </form>
            )}
          </section>
        </>
      )}
      {view === "journey" && <Journey thread={thread} />}
      {view === "brief" && (
        <section className="focused-artifact" aria-label="Agreed brief">
          <p className="brief-copy">{thread.brief}</p>
          <p className="muted-note">
            This demo builds a sample ideas inbox. Your brief is preserved for
            the connected workflow.
          </p>
          <Button onClick={() => act("build", "conversation")}>
            Agree & build prototype <ArrowUpRight size={14} />
          </Button>
        </section>
      )}
      {/* Keep the preview mounted so trying another view doesn't erase interaction state. */}
      {thread.revision > 0 && (
        <section
          hidden={view !== "prototype"}
          className="focused-artifact"
          aria-label="Prototype preview"
        >
          <Preview thread={thread} />
          <div className="prototype-actions">
            <span className="muted-note">
              Revision {thread.revision} · interactive sample
            </span>
            {thread.phase === "prototype" ? (
              <Button onClick={() => act("review", "release")}>
                Review release <ArrowUpRight size={14} />
              </Button>
            ) : (
              <Button variant="outline" onClick={() => navigate("release")}>
                View release
              </Button>
            )}
          </div>
        </section>
      )}
      {view === "release" && (
        <section
          className="focused-artifact release-card"
          aria-label="Release review"
        >
          {thread.phase === "released" ? (
            <>
              {thread.records.migrated && !thread.records.releases.length && (
                <p className="muted-note">
                  Observed in saved demo state. Original release time, approval,
                  and evidence are unavailable.
                </p>
              )}
              <h2>
                <Check size={18} /> Revision {thread.revision} released in demo
              </h2>
              <p>Nothing was deployed to a live environment.</p>
            </>
          ) : (
            <>
              <dl className="release-facts">
                <div>
                  <dt>Version</dt>
                  <dd>Revision {thread.approvedRevision}</dd>
                </div>
                <div>
                  <dt>Environment</dt>
                  <dd>Demo</dd>
                </div>
                <div>
                  <dt>Evidence</dt>
                  <dd>Sample interaction only</dd>
                </div>
                <div>
                  <dt>Approver</dt>
                  <dd>
                    {thread.members
                      .filter(
                        (member: { id: string; name: string; role: string }) =>
                          member.role === "reviewer",
                      )
                      .map(
                        (member: { id: string; name: string; role: string }) =>
                          member.name,
                      )
                      .join(" or ") || approver?.name}
                  </dd>
                </div>
              </dl>
              {releaseReviewer && (
                <label className="participant">
                  Demo participant
                  <select
                    aria-label="Demo participant"
                    value={actor}
                    onChange={(event) => setActor(event.target.value)}
                  >
                    {thread.members.map(
                      (member: { id: string; name: string; role: string }) => (
                        <option key={member.id} value={member.id}>
                          {member.name} · {member.role}
                        </option>
                      ),
                    )}
                  </select>
                </label>
              )}
              <p className="muted-note">
                No production checks or deployment are connected. New feedback
                clears this approval.
              </p>
              <Button
                disabled={
                  releaseReviewer
                    ? !thread.members.some(
                        (member: { id: string; name: string; role: string }) =>
                          member.id === actor && member.role === "reviewer",
                      )
                    : actor !== approver?.id
                }
                onClick={() =>
                  act(
                    thread.records.approvals.some(
                      (a: { status: string; revision: number }) =>
                        a.status === "pending" &&
                        a.revision === thread.revision,
                    )
                      ? "release"
                      : "review",
                  )
                }
              >
                {thread.records.approvals.some(
                  (a: { status: string; revision: number }) =>
                    a.status === "pending" && a.revision === thread.revision,
                )
                  ? "Approve & simulate release"
                  : "Start a new review"}
              </Button>
            </>
          )}
          <Button variant="link" onClick={() => navigate("prototype")}>
            View prototype <ArrowUpRight size={14} />
          </Button>
        </section>
      )}
      {view === "people" && (
        <section className="people-panel" aria-label="Thread participants">
          <ul className="people-list">
            {thread.members.map(
              (member: { id: string; name: string; role: string }) => (
                <li key={member.id}>
                  <span>{member.name}</span>
                  <span>{member.role}</span>
                </li>
              ),
            )}
          </ul>
          <form
            onSubmit={(event) => {
              event.preventDefault();
              invite();
            }}
          >
            <label htmlFor="member-name">Bring someone in</label>
            <div className="invite-row">
              <Input
                id="member-name"
                placeholder="Name"
                maxLength={80}
                value={memberName}
                onChange={(event) => setMemberName(event.target.value)}
                required
              />
              <Button type="submit" disabled={!memberName.trim()}>
                Add person
              </Button>
            </div>
            <label className="reviewer-choice">
              <input
                type="checkbox"
                checked={reviewer}
                onChange={(event) => setReviewer(event.target.checked)}
              />{" "}
              Ask them to approve releases
            </label>
          </form>
          <p className="muted-note">
            Demo participants stay in this browser. No invitation is sent.
          </p>
        </section>
      )}
      {view === "handoff" && (
        <section className="handoff-card">
          <p>
            Copy this thread’s context into your assistant. Bring its response
            back to the conversation.
          </p>
          <div className="assistant-options">
            {["ChatGPT", "Claude"].map((name) => (
              <Button
                key={name}
                variant={name === destination ? "secondary" : "outline"}
                aria-pressed={name === destination}
                onClick={() => {
                  setDestination(name);
                  setCopied("");
                }}
              >
                {name}
              </Button>
            ))}
          </div>
          <textarea
            aria-label="Assistant handoff context"
            readOnly
            value={context}
          />
          <Button onClick={copy}>
            <Copy size={14} /> Copy for {destination}
          </Button>
          <p role="status">{copied}</p>
          <p className="muted-note">
            Manual handoff in this demo. Private assistant conversations are not
            imported.
          </p>
        </section>
      )}
      {error && (
        <p role="alert" className="form-error">
          {error}
        </p>
      )}
    </article>
  );
}
