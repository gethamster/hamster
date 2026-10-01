import { PinButton, type PinTarget } from "./PinButton";
import { pinKey } from "./pins.mjs";
import { Journey } from "./RecordsView";
import {
  ContextPanel,
  BuildSetup,
  ThreadArtifacts,
  ReleaseReview,
} from "./ThreadJobs";
import { jobsFor, handoffContext } from "./jobs.mjs";
import { useEffect, useRef, useState } from "react";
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
  | "journey"
  | "context"
  | "artifacts";

export function Detail({
  thread,
  update,
  back,
  pinned,
  togglePin,
  pins,
  toggleRecordPin,
}: {
  thread: Thread;
  update: (t: Thread) => void;
  back: () => void;
  pinned: boolean;
  togglePin: () => void;
  pins: PinTarget[];
  toggleRecordPin: (target: PinTarget) => void;
}) {
  function recordPin(
    section: PinTarget["section"],
    record: { id: string; title?: string },
  ) {
    const target: PinTarget = {
      section,
      threadId: thread.id,
      id: record.id,
      title: record.title || thread.title,
    };
    return (
      <PinButton
        pinned={pins.some((p) => pinKey(p) === pinKey(target))}
        onClick={() => toggleRecordPin(target)}
      />
    );
  }
  const currentPrototype = thread.records.prototypes.find(
    (p: { revision: number }) => p.revision === thread.revision,
  );
  const currentRelease = thread.records.releases.find(
    (p: { revision: number }) => p.revision === thread.revision,
  );
  const currentApproval = thread.records.approvals.find(
    (p: { revision: number }) => p.revision === thread.revision,
  );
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
  const context = handoffContext(thread);
  async function copy() {
    try {
      await navigator.clipboard.writeText(context);
      setCopied(`Context copied for ${destination}. Paste it into your chat.`);
    } catch {
      setCopied("Clipboard unavailable. Select and copy the context below.");
    }
  }
  function invite() {
    try {
      const updated = addMember(thread, memberName, "member");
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
      setError("");
    } catch (e) {
      setError((e as Error).message);
    }
  }
  function openPrototype() {
    if (thread.phase === "building") act("complete", "prototype");
    else navigate(thread.revision ? "prototype" : "brief");
  }
  const primaryView = ["people", "context", "handoff", "journey"].includes(view)
    ? "conversation"
    : view === "brief"
      ? "prototype"
      : view;
  return (
    <article className="thread-detail flow-detail">
      <Button variant="ghost" size="sm" className="back-link" onClick={back}>
        Threads
      </Button>
      <div className="focus-heading">
        <h1 ref={heading} tabIndex={-1}>
          {thread.title}
        </h1>
        <div className="thread-tools">
          <PinButton pinned={pinned} onClick={togglePin} />
          <Button variant="ghost" size="sm" onClick={() => navigate("people")}>
            {thread.members.length === 1
              ? "Add people"
              : `${thread.members.length} people`}
          </Button>
          <Button variant="ghost" size="sm" onClick={() => navigate("context")}>
            Links
            {jobsFor(thread).context.length
              ? ` (${jobsFor(thread).context.length})`
              : ""}
          </Button>
          <Button variant="ghost" size="sm" onClick={() => navigate("handoff")}>
            Use in ChatGPT or Claude
          </Button>
        </div>
      </div>
      <nav className="thread-tabs" aria-label="Thread sections">
        <button
          aria-current={primaryView === "conversation" ? "page" : undefined}
          onClick={() => navigate("conversation")}
        >
          Discussion
        </button>
        <button
          aria-current={primaryView === "artifacts" ? "page" : undefined}
          onClick={() => navigate("artifacts")}
        >
          Artifacts
        </button>
        <button
          aria-current={primaryView === "prototype" ? "page" : undefined}
          onClick={openPrototype}
        >
          Prototype
        </button>
        <button
          aria-current={primaryView === "release" ? "page" : undefined}
          onClick={() => navigate("release")}
          disabled={!thread.revision}
        >
          Release
        </button>
      </nav>
      {view === "conversation" && (
        <>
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
                        {m.author === "You"
                          ? "Y"
                          : m.author.startsWith("Sam")
                            ? "S"
                            : m.author.slice(0, 1)}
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
                  <span>Type @ to mention someone</span>
                  <Button
                    size="sm"
                    type="submit"
                    aria-label="Send message"
                    disabled={!draft.trim()}
                  >
                    Send
                  </Button>
                </div>
              </form>
            )}
          </section>

          <div className="discussion-next">
            <Button variant="link" onClick={openPrototype}>
              {thread.phase === "discovery"
                ? "Build a prototype"
                : "Open prototype"}
            </Button>
            <Button variant="link" onClick={() => navigate("journey")}>
              View history
            </Button>
          </div>
        </>
      )}
      {view === "journey" && <Journey thread={thread} />}
      {view === "artifacts" && (
        <ThreadArtifacts
          thread={thread}
          update={update}
          onError={setError}
          renderPin={(record) => recordPin("Artifacts", record)}
        />
      )}
      {view === "context" && (
        <ContextPanel thread={thread} update={update} onError={setError} />
      )}
      {view === "brief" && (
        <BuildSetup
          thread={thread}
          update={update}
          onError={setError}
          done={() => setView("conversation")}
        />
      )}
      {thread.revision > 0 && (
        <section
          hidden={view !== "prototype"}
          className="focused-artifact"
          aria-label="Prototype preview"
        >
          <div className="section-actions">
            <p>Version {thread.revision} · Running sample</p>
            {currentPrototype && recordPin("Prototypes", currentPrototype)}
            <Button
              variant="outline"
              size="sm"
              onClick={() =>
                thread.phase === "prototype"
                  ? act("review", "release")
                  : navigate("release")
              }
            >
              {thread.phase === "released" ? "View release" : "Review release"}
            </Button>
          </div>
          <Preview thread={thread} />
          <details className="technical-changes">
            <summary>Changes & code</summary>
            <p>
              {thread.feedback
                ? `Requested in version ${thread.revision}: ${thread.feedback}`
                : "The sample provides the core interaction for this idea. Changes from discussion are recorded for delivery."}
            </p>
            <p className="muted-note">
              Illustrative change summary and code. No branch has been built or
              modified.
            </p>
            {jobsFor(thread).build.repository && (
              <a
                href={jobsFor(thread).build.repository}
                target="_blank"
                rel="noreferrer"
              >
                Source repository
              </a>
            )}
            <pre>
              <code>{`// Illustrative component structure\nfunction Prototype() {\n  const [items, setItems] = useState([]);\n  return <Workspace items={items} onChange={setItems} />;\n}`}</code>
            </pre>
          </details>
        </section>
      )}
      {view === "release" && (
        <ReleaseReview
          thread={thread}
          update={update}
          onError={setError}
          openPrototype={openPrototype}
          pinControl={
            currentRelease
              ? recordPin("Releases", currentRelease)
              : currentApproval
                ? recordPin("Approvals", currentApproval)
                : null
          }
        />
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
          </form>
          <p className="muted-note">
            People are simulated in this walkthrough. No invitation is sent.
          </p>
        </section>
      )}
      {view === "handoff" && (
        <section className="handoff-card">
          <p>
            Copy the thread into your assistant, then bring its response back
            here.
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
          <Button onClick={copy}>Copy for {destination}</Button>
          <p role="status">{copied}</p>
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
