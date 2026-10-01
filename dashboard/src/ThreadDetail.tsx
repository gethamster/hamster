import { artifactTimeline } from "./artifact-timeline.mjs";
import { ArtifactMessageLinks } from "./components/ArtifactMessageLinks";
import {
  ThreadNavigation,
  ThreadBackButton,
  ThreadMessageAction,
} from "./components/ThreadNavigation";
import { useThreadViewState } from "./components/useThreadViewState";
import { PeoplePanel } from "./components/PeoplePanel";
import {
  Link,
  UserPlus,
  X,
  Files,
  AppWindow,
  Rocket,
  PanelRightOpen,
  Copy,
  Check,
  History,
} from "lucide-react";
import { Panel, ReorderablePanels } from "./components/ReorderablePanels";
import { usePageScrollReset } from "./components/PageShell";
import { ChatComposer } from "./components/ChatComposer";
import { MessageBubble } from "./components/MessageBubble";
import { PanelAddAction } from "./components/PanelAddAction";
import { PanelActions } from "./components/PanelActions";
import { PageHeader } from "./components/PageHeader";
import { PageTabs } from "./components/PageTabs";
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
import { createThread, addMember, transition } from "./workflow.mjs";
import { PrototypePanel } from "./PrototypePanel";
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
  pinned,
  togglePin,
  pins,
  toggleRecordPin,
  navigationKey,
  selectedRecordId,
  conversation,
  conversations,
  onOpenThread,
  onCreateChild,
  onSend,
  onMessage,
  onOpenRecord,
}: {
  navigationKey: number;
  selectedRecordId?: string;
  conversation: {
    id: string;
    title: string;
    parentId: string | null;
    object: { kind: string; recordId: string } | null;
    messages: {
      author: string;
      text: string;
      sourceId?: string;
      destinationId?: string;
    }[];
    handoff: string;
  };
  conversations: { id: string; title: string; parentId: string | null }[];
  onOpenThread: (id: string) => void;
  onCreateChild: (title: string, handoff: string) => void;
  onSend: (destinationId: string, text: string) => void;
  onMessage: (text: string) => void;
  onOpenRecord: (kind: string, id: string, updated?: Thread) => void;
  thread: Thread;
  update: (t: Thread) => void;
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
  const defaultView: View =
    conversation.object?.kind === "artifact"
      ? "artifacts"
      : conversation.object?.kind === "prototype"
        ? "prototype"
        : conversation.object?.kind === "release"
          ? "release"
          : "conversation";
  const { view, setView, draft, setDraft, scrollRef, recordId, setRecordId } =
    useThreadViewState<View>(conversation.id, defaultView);
  useEffect(() => {
    if (selectedRecordId) {
      setRecordId(selectedRecordId);
      setView(defaultView);
    }
  }, [selectedRecordId]);
  const [artifactBrowsing, setArtifactBrowsing] = useState(false);
  const [creatingArtifact, setCreatingArtifact] = useState(false);
  const activeArtifactId =
    !artifactBrowsing && conversation.object?.kind === "artifact"
      ? recordId || conversation.object.recordId
      : undefined;
  const activeArtifact = [
    ...jobsFor(thread).artifacts,
    ...thread.records.artifacts,
  ].find((artifact) => artifact.id === activeArtifactId);
  useEffect(() => {
    setArtifactBrowsing(false);
    setCreatingArtifact(false);
  }, [navigationKey]);
  const [actor, setActor] = useState("owner");
  const composer = useRef<HTMLTextAreaElement>(null);
  const [cursor, setCursor] = useState(0);
  const [mentionIndex, setMentionIndex] = useState(0);
  const [peopleAddRequest, setPeopleAddRequest] = useState(0);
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
      setPeopleAddRequest((value) => value + 1);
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
  usePageScrollReset(view);
  useEffect(() => {
    if (view === "conversation" && pendingCaret.current !== null) {
      composer.current?.focus();
      composer.current?.setSelectionRange(
        pendingCaret.current,
        pendingCaret.current,
      );
      pendingCaret.current = null;
    } else heading.current?.focus({ preventScroll: true });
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
    if (
      next === "prototype" &&
      currentPrototype &&
      conversation.object?.kind !== "prototype"
    ) {
      onOpenRecord("prototype", currentPrototype.id);
      return;
    }
    if (next === "release" && conversation.object?.kind !== "release") {
      onOpenRecord(
        "release",
        currentRelease?.id || currentApproval?.id || "release",
      );
      return;
    }
    if (next === "artifacts") setArtifactBrowsing(true);
    setView(next);
  }
  function act(action: string, next?: View) {
    try {
      if (action === "message" && conversation.parentId) onMessage(draft);
      else {
        const updated = transition(thread, action, actor, draft);
        update(updated);
        if (next === "prototype" || next === "release") {
          const record =
            next === "prototype"
              ? updated.records.prototypes.at(-1)
              : updated.records.approvals.at(-1);
          onOpenRecord(next, record?.id || next, updated);
        }
      }
      if (action === "message") setDraft("");
      setError("");
      if (next) setView(next);
    } catch (e) {
      setError((e as Error).message);
    }
  }
  const messageArtifacts =
    conversation.id === thread.id
      ? artifactTimeline(conversation.messages, thread.records?.artifacts || [])
      : [];
  const transcript = conversation.messages
    .map((m) => {
      const source = m.sourceId
        ? conversations.find((node) => node.id === m.sourceId)?.title
        : m.author;
      return `${source || m.author}: ${m.text}`;
    })
    .join("\n\n");
  const context = [
    conversation.parentId
      ? [conversation.title, conversation.handoff].filter(Boolean).join("\n\n")
      : handoffContext(thread),
    transcript,
  ]
    .filter(Boolean)
    .join("\n\n");
  async function copy() {
    try {
      await navigator.clipboard.writeText(context);
      setCopied("Prompt copied.");
    } catch {
      setCopied("Clipboard unavailable. Select and copy the context below.");
      navigate("handoff");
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
      return true;
    } catch (e) {
      setError((e as Error).message);
      return false;
    }
  }
  function openPrototype() {
    if (thread.phase === "building") act("complete", "prototype");
    else navigate(thread.revision ? "prototype" : "brief");
  }
  const pageTitle =
    view === "brief"
      ? "Build prototype"
      : view === "prototype"
        ? "Prototype"
        : view === "release"
          ? "Release"
          : view === "artifacts"
            ? "Artifacts"
            : view === "people"
              ? "People"
              : view === "context"
                ? "Links"
                : view === "handoff"
                  ? "Assistant context"
                  : "History";
  return (
    <article className="thread-detail flow-detail">
      <ReorderablePanels
        scope={`thread-panes:${thread.id}`}
        className="workspace-panes"
      >
        <Panel id="chat" label="Chat" minWidth={320}>
          <PageHeader
            title={conversation.title}
            titleRef={heading}
            leading={
              <ThreadBackButton
                current={conversation}
                nodes={conversations}
                onOpen={onOpenThread}
                flush
              />
            }
            actions={
              <>
                <ThreadNavigation
                  current={conversation}
                  nodes={conversations}
                  onOpen={onOpenThread}
                  onCreate={onCreateChild}
                />
                {view === "conversation" && (
                  <Button
                    variant="ghost"
                    size="icon-sm"
                    aria-label="Open work panel"
                    title="Open work panel"
                    onClick={() => navigate("artifacts")}
                  >
                    <PanelRightOpen size={17} />
                  </Button>
                )}
                <Button
                  variant="ghost"
                  size="icon-sm"
                  aria-label="Copy prompt"
                  title={copied === "Prompt copied." ? copied : "Copy prompt"}
                  onClick={copy}
                >
                  {copied === "Prompt copied." ? (
                    <Check size={17} />
                  ) : (
                    <Copy size={17} />
                  )}
                </Button>
                <PinButton pinned={pinned} onClick={togglePin} />
              </>
            }
          />
          <span className="sr-only" role="status">
            {copied}
          </span>
          <section className="conversation" aria-label="Conversation">
            <div ref={scrollRef} className="messages">
              {conversation.handoff && (
                <p className="thread-handoff">{conversation.handoff}</p>
              )}
              {conversation.messages.map(
                (
                  m: {
                    author: string;
                    text: string;
                    sourceId?: string;
                    destinationId?: string;
                  },
                  index: number,
                ) => (
                  <MessageBubble
                    author={
                      m.sourceId && m.sourceId !== conversation.id
                        ? conversations.find((n) => n.id === m.sourceId)
                            ?.title || "Thread"
                        : m.author
                    }
                    outgoing={
                      m.sourceId
                        ? m.sourceId === conversation.id
                        : m.author === "You"
                    }
                    key={index}
                    actions={
                      <ThreadMessageAction
                        currentId={conversation.id}
                        nodes={conversations}
                        text={m.text}
                        onSend={onSend}
                      />
                    }
                  >
                    {m.sourceId && (
                      <button
                        className="thread-message-link"
                        onClick={() =>
                          onOpenThread(
                            m.sourceId === conversation.id
                              ? m.destinationId!
                              : m.sourceId!,
                          )
                        }
                      >
                        {m.sourceId === conversation.id ? "To " : "From "}
                        {
                          conversations.find(
                            (n) =>
                              n.id ===
                              (m.sourceId === conversation.id
                                ? m.destinationId
                                : m.sourceId),
                          )?.title
                        }
                      </button>
                    )}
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
                    <ArtifactMessageLinks
                      files={messageArtifacts[index] || []}
                      onOpen={(id) => onOpenRecord("artifact", id)}
                    />
                  </MessageBubble>
                ),
              )}
            </div>
            <ChatComposer
              actions={[
                {
                  label: "Add people",
                  icon: <UserPlus size={16} aria-hidden="true" />,
                  onSelect: () => navigate("people"),
                },
                {
                  label: "Add link",
                  icon: <Link size={16} aria-hidden="true" />,
                  onSelect: () => navigate("context"),
                },
              ]}
              error={view === "conversation" ? error : undefined}
              value={draft}
              label="Message the thread"
              textareaRef={composer}
              onSubmit={() => act("message")}
              textareaProps={{
                role: "combobox",
                "aria-expanded": mentionOpen,
                "aria-autocomplete": "list",
                "aria-controls": mentionOpen ? "mention-options" : undefined,
                "aria-activedescendant": mentionOpen
                  ? `mention-option-${activeMention}`
                  : undefined,
                placeholder:
                  thread.phase === "discovery"
                    ? "What should we build?"
                    : ["building", "released"].includes(thread.phase)
                      ? "Message the thread…"
                      : "What would you change?",
                maxLength: 4000,
                onChange: (event) => {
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
                },
                onSelect: (event) =>
                  setCursor(event.currentTarget.selectionStart),
                onKeyDown: (event) => {
                  if (
                    !mentionOpen ||
                    event.nativeEvent.isComposing ||
                    event.nativeEvent.keyCode === 229
                  )
                    return;
                  if (event.key === "ArrowDown" || event.key === "ArrowUp") {
                    event.preventDefault();
                    setMentionIndex(
                      (activeMention +
                        (event.key === "ArrowDown" ? 1 : matches.length)) %
                        (matches.length + 1),
                    );
                  } else if (event.key === "Enter" && !event.shiftKey) {
                    event.preventDefault();
                    chooseMention(activeMention);
                  } else if (event.key === "Escape") {
                    event.preventDefault();
                    setMentionDismissed(true);
                  }
                },
              }}
              suggestions={
                mentionOpen && (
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
                )
              }
            />
          </section>
        </Panel>
        <Panel
          id="page"
          label={pageTitle}
          minWidth={320}
          hidden={view === "conversation"}
        >
          <div className="docked-page-heading">
            <PanelActions
              items={[
                {
                  label: "History",
                  icon: History,
                  active: view === "journey",
                  onClick: () => navigate("journey"),
                },
                {
                  label: "People",
                  icon: UserPlus,
                  active: view === "people",
                  onClick: () => navigate("people"),
                },
                {
                  label: "Links",
                  icon: Link,
                  active: view === "context",
                  onClick: () => navigate("context"),
                },
                {
                  label: "Artifacts",
                  icon: Files,
                  active: view === "artifacts",
                  onClick: () => navigate("artifacts"),
                },
                {
                  label: "Prototype",
                  icon: AppWindow,
                  active: view === "prototype" || view === "brief",
                  onClick: openPrototype,
                },
                {
                  label: "Release",
                  icon: Rocket,
                  active: view === "release",
                  disabled: !thread.revision,
                  onClick: () => navigate("release"),
                },
              ]}
            />
            <div className="panel-toolbar-actions">
              {view === "artifacts" && (
                <>
                  <PanelAddAction
                    compact
                    label="Create artifact"
                    open={creatingArtifact}
                    onToggle={() => setCreatingArtifact(!creatingArtifact)}
                  />
                  {activeArtifact &&
                    !creatingArtifact &&
                    recordPin("Artifacts", activeArtifact)}
                </>
              )}
              <Button
                variant="ghost"
                size="icon-sm"
                aria-label="Close page"
                title="Close page"
                onClick={() => navigate("conversation")}
              >
                <X size={16} />
              </Button>
            </div>
          </div>
          {error && (
            <p role="alert" className="form-error">
              {error}
            </p>
          )}
          {view === "journey" && (
            <Journey
              thread={thread}
              onOpenArtifact={(id) => onOpenRecord("artifact", id)}
            />
          )}
          {view === "artifacts" && (
            <ThreadArtifacts
              thread={thread}
              browsing={artifactBrowsing}
              selectedRecordId={
                !artifactBrowsing && conversation.object?.kind === "artifact"
                  ? recordId || conversation.object.recordId
                  : undefined
              }
              creating={creatingArtifact}
              onCreatingChange={setCreatingArtifact}
              onOpenRecord={(id, updated) => {
                setArtifactBrowsing(false);
                onOpenRecord("artifact", id, updated);
              }}
              update={update}
              onError={setError}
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
              <PrototypePanel
                thread={thread}
                pinControl={
                  currentPrototype && recordPin("Prototypes", currentPrototype)
                }
              />
            </section>
          )}
          {view === "release" && (
            <ReleaseReview
              onFollowUp={(text) =>
                onCreateChild(
                  text.slice(0, 85),
                  `Observation from release v${thread.revision}:\n${text}\n\nDecide what to improve next.`,
                )
              }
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
            <PeoplePanel
              members={thread.members}
              secondApprover={jobsFor(thread).secondApprover}
              name={memberName}
              onNameChange={setMemberName}
              onAdd={invite}
              key={peopleAddRequest}
              initiallyAdding={!!pendingMention.current}
              onMention={(member) => {
                const base = draft + (draft && !/\s$/.test(draft) ? " " : "");
                const next = insertMention(
                  base,
                  { start: base.length, end: base.length, query: "" },
                  member.name,
                );
                if (next.text.length > 4000) {
                  setError("The message is too long to add this mention.");
                  return;
                }
                setDraft(next.text);
                setCursor(next.cursor);
                pendingCaret.current = next.cursor;
                navigate("conversation");
                setMentionDismissed(true);
              }}
            />
          )}
          {view === "handoff" && (
            <section className="handoff-card">
              <p>
                Copy the thread into your assistant, then bring its response
                back here.
              </p>
              <PageTabs
                ariaLabel="Assistant"
                items={["ChatGPT", "Claude"].map((name) => ({
                  value: name,
                  label: name,
                }))}
                value={destination}
                onChange={(name) => {
                  setDestination(name);
                  setCopied("");
                }}
              />
              <textarea
                aria-label="Assistant handoff context"
                readOnly
                value={context}
              />
              <Button onClick={copy}>Copy for {destination}</Button>
              <p role="status">{copied}</p>
            </section>
          )}
        </Panel>
      </ReorderablePanels>
    </article>
  );
}
