import { ThreadBuildGuide } from "./ThreadBuildGuide";
import type { FirstRunStatus } from "./first-run";
import { ThreadQuestions } from "./ThreadArtifactList";
import { FollowsFrom, ThreadClosure } from "./ThreadClosure";
import { ThreadWork } from "./ThreadWork";
import { ThreadActionsMenu, useTeamWorkActions, WorkStopConfirmation, type StopSurface } from "./TeamWorkActions";
import { AGENT_TAKES_TEXT_ONLY, canStop, deliveryAgentTakes, messagesReachChief } from "./work-summary-text.mjs";
import { THREAD_WORDS } from "./mcp-apps-cards.mjs";
import { ThreadActivityIndicator } from "./components/ThreadActivityIndicator";
import { workEnded } from "./thread-activity.mjs";
import { FailedTurn } from "./components/FailedTurn";
import { ModelFallbackAsk } from "./components/ModelFallbackAsk";
import type { ThreadActivityStatus } from "./useThreadActivityStatus";
import { recoveryDividerIndex, recoveryDividerText } from "./recovery-notice.mjs";
import { activeHolds, exchangeMessages, helpWaiting, mergeJoins, remainingWork, shownMessages, timelineEvents, timelinePlacements, trailingSandboxStart, type HelpState, type MessageAbout, type Pickup, type TimelineEvent } from "./thread-timeline.mjs";
import { PickupNotes } from "./components/PickupNotes";
import { foldedNodes } from "./TimelineFold";
import { AboutPill, ClampedText } from "./components/MessageAbout";
import { HelpLabel } from "./components/HelpLabel";
import { ClaimLabel, RemainingWork } from "./components/RemainingWork";
import { ThreadStanding } from "./components/HoldBadge";
import { inTimeOrder } from "./timeline-order.mjs";
import { TimelineEventLine } from "./TimelineEventLine";
import { previewPlacements } from "./preview-line.mjs";
import { PreviewLine } from "./PreviewLine";
import { walkthroughs } from "./walkthrough-line.mjs";
import { MediaCard } from "./MediaCard";
import { mediaCards, messageMediaCard, referencedMedia, screenshotsOutsideMedia, walkthroughCard } from "./media-card.mjs";
import { useAgentConversation } from "./useAgentConversation";
import type { PageAgent } from "./agent-intelligence";
import { ApiError, apiSession, type ThreadCommand, type Session } from "./api";
import { pendingBubbles, reservationName } from "./message-outbox.mjs";
import { threadMessages } from "./thread-message-send";
import { wakeForThread } from "./chief-wake";
import { runAction } from "./run-action";
import { useMountEffect } from "./hooks/useMountEffect";
import { UncertainLines, useThreadAction } from "./thread-action";
import { LifecycleQuestions } from "./LifecyclePanel";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { PageContent } from "./components/PageContent";
import { artifactTimeline } from "./artifact-timeline.mjs";
import { ArtifactMessageLinks } from "./components/ArtifactMessageLinks";
import {
  ThreadBackButton,
  ThreadMessageAction,
} from "./components/ThreadNavigation";
import { ThreadEvidence } from "./ThreadEvidence";
import { useThreadViewState } from "./components/useThreadViewState";
import { useFollowLatest } from "./components/useFollowLatest";
import { useVirtualWindow, VIRTUAL_ROW } from "./hooks/useVirtualWindow";
import { JumpToLatest } from "./components/JumpToLatest";
import { useScrollbarSize } from "./components/useScrollbarSize";
import { PRODUCT_NAME } from "./product-name.mjs";
import {
  Link,
  UserPlus,
  X,
} from "lucide-react";
import { PanelOpenIcon } from "./components/PanelOpenIcon";
import { Panel, ReorderablePanels, useStackedPanes } from "./components/ReorderablePanels";
import { usePageScrollReset } from "./components/PageShell";
import { ChatComposer } from "./components/ChatComposer";
import { ComposerAttachments, useComposerAttachments } from "./components/ComposerAttachments";
import { MessageAttachments, type MessageAttachment } from "./components/MessageAttachments";
import { handleListboxKey } from "./components/listbox-keys";
import { MessageBubble } from "./components/MessageBubble";
import { EvidenceDisclosure } from "./components/EvidenceDisclosure";
import { sameMessageAuthor } from "./message-author.mjs";
import { timestampBefore } from "./chat-timestamp.mjs";
import { CHAT_TIMESTAMP, ChatTimestamp } from "./components/ChatTimestamp";
import { MarkdownView } from "./MarkdownView";
import { PanelAddAction } from "./components/PanelAddAction";
import { PageHeader } from "./components/PageHeader";
import { PageTabs } from "./components/PageTabs";
import { PinButton } from "./PinButton";
import { Journey } from "./Journey";
import {
  ContextPanel,
  ThreadArtifacts,
  ReleaseReview,
} from "./ThreadJobs";
import { conversationResource } from "./conversations.mjs";
import { handoffContext } from "./jobs.mjs";
import { normalizeThreadView } from "./thread-view.mjs";
import { threadRoute } from "./threads.mjs";
import { effectiveHash, navigate as navigateUrl, threadUrl } from "./navigation.mjs";
import { signalsHash } from "./signals.mjs";
import { isSessionExpired, keepDraftForSignIn, takeExpiredDraft, SESSION_EXPIRED_MESSAGE } from "./session-expiry.mjs";
import { Fragment, type ReactNode, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import { flushSync } from "react-dom";
import { cn } from "cn";
import { Button } from "@/components/ui/button";
import { WorkDrawer } from "./components/WorkDrawer";
import { MilestoneBadge } from "./components/MilestoneBadge";
import { ComposerMilestonePicker, type ExplicitCommentMilestone } from "./components/ComposerMilestonePicker";
import { ThreadOverview } from "./components/ThreadOverview";
import { deriveThreadContext, deriveVisualAids } from "./thread-overview.mjs";
import {
  isKeyMediaCard,
  isKeyTimelineEvent,
  messageMilestone,
  resolveMilestoneMessageIndex,
  threadMilestones,
  type MilestoneTarget,
} from "./thread-milestones.mjs";
import { shortDate } from "./reader-dates.mjs";
import type { ConversationNode, ThreadDetail } from "./thread-shapes";
import type { UndeliveredMessage } from "./api";
import { PrototypePanel } from "./PrototypePanel";
import {
  mentionQuery,
  matchingMembers,
  insertMention,
  mentionSegments,
} from "./mentions.mjs";
import { userMessage } from "./api-errors.mjs";
import { readPanelOpen, writePanelOpen } from "./panel-preference.mjs";
type View =
  | "conversation"
  | "brief"
  | "prototype"
  | "release"
  | "handoff"
  | "people"
  | "journey"
  | "context"
  | "evidence"
  | "artifacts";

export function Detail({
  firstRun, connectGuideUrl, browserOnly,
  thread,
  activity,
  command,
  currentUserId,
  activeProjectId,
  projects,
  pinned,
  togglePin,
  navigationKey,
  selectedRecordId,
  conversation,
  conversations,
  onOpenThread,
  onCreateChild,
  onSend,
  onMessage,
  onResend,
  onRetryMessage,
  onOpenRecord,
  navigationNodes,
  inbox,
  needsYou = false,
  agent,
}: {
  firstRun?: FirstRunStatus;
  browserOnly?: boolean;
  connectGuideUrl?: string | null;
  inbox?: ReactNode;
  /** The inbox has items waiting on the reader. */
  needsYou?: boolean;
  /** What the page's repeated read says about the open conversation's agent. */
  agent?: PageAgent;
  navigationNodes: { id: string; title: string; parentId: string | null }[];
  navigationKey: number;
  selectedRecordId?: string;
  conversation: ConversationNode;
  conversations: { id: string; title: string; parentId: string | null }[];
  onOpenThread: (id: string) => void;
  onCreateChild: (title: string, handoff: string) => Promise<void>;
  onSend: (destinationId: string, text: string) => Promise<void>;
  /** Sends a message optimistically; null, sending nothing, while the conversation has one reserved. */
  onMessage: (text: string, files: MessageAttachment[]) => Promise<ThreadDetail> | null;
  /** Resends the conversation's unconfirmed message with its reserved operation. */
  onResend: () => Promise<ThreadDetail> | null;
  /** Resends a stored message that Chief did not receive, with its original operation. */
  onRetryMessage: (message: UndeliveredMessage) => Promise<void>;
  onOpenRecord: (kind: string, id: string) => void;
  thread: ThreadDetail;
  activity: ThreadActivityStatus;
  command: ThreadCommand;
  currentUserId: string;
  activeProjectId?: string;
  projects: Session["projects"];
  pinned: boolean;
  togglePin: () => void;
}) {
  const agentId=(conversation.id===thread.id || (conversation.object && conversation.object.kind!=="artifact"))?thread.conversationId:thread.records.artifacts.find((record)=>record.id===conversation.object?.recordId)?.conversationId||thread.discussions.find((discussion)=>discussion.id===conversation.id)?.conversationId;
  const {messages:agentMessages,failedTurn,failedReason,refusedKey,refusal:agentRefusal,expectMessage}=useAgentConversation(agentId ?? undefined,agent);
  const messageArtifacts =
    conversation.id === thread.id
      ? artifactTimeline(conversation.messages, thread.records?.artifacts || [])
      : [];
  const merged:(typeof conversation.messages[number]&{assistant?:boolean;files?:typeof messageArtifacts[number];metadata?:string|null;exchange?:boolean;outgoing?:boolean;about?:MessageAbout;pickedUp?:Pickup[];help?:HelpState;claim?:string;milestone?:string})[]=[
    // Chief's opening line goes when it restates the title or the start line carries it (`shownMessages`).
    ...(conversation.id === thread.id ? shownMessages(thread, conversation.messages.map((message,index)=>({...message,files:messageArtifacts[index]})))
      : conversation.messages),
    ...agentMessages.filter(message=>message.role==="assistant").map(message=>({id:message.id,author:"Chief",text:message.text,at:message.at,assistant:true})),
    // Teammate messages that name this thread are people's words on it, so they read as bubbles too.
    ...(conversation.id === thread.id ? exchangeMessages(thread) : []),
  ];
  // Interleave people and Chief by time when every message has one; otherwise people first, then Chief.
  const timed=merged.every(message=>message.at&&!Number.isNaN(Date.parse(message.at)));
  const ordered=timed?merged.sort((a,b)=>Date.parse(a.at!)-Date.parse(b.at!)):merged;
  // A person's local-session join is its own line, told at once (`mergeJoins`).
  const joined = conversation.id === thread.id ? mergeJoins(timelineEvents(thread), ordered) : { events: [], messages: ordered };
  const [filterMode, setFilterMode] = useState<"all" | "key">("all");
  useEffect(() => { setFilterMode("all"); }, [conversation.id]);
  const [surfaceOverride, setSurfaceOverride] = useState<{ id: string; mode: "overview" | "timeline" } | null>(null);
  const milestones = useMemo(
    () => (conversation.id === thread.id ? threadMilestones(thread) : []),
    [conversation.id, thread.id, thread.conversation, thread.media, thread.teamWork, thread.records?.artifacts, thread.knowledgeProposals, thread.holds, thread.members],
  );
  const visualAids = useMemo(
    () => (conversation.id === thread.id ? deriveVisualAids(thread) : { proposed: null, asBuilt: null, totalMediaCount: 0 }),
    [conversation.id, thread.id, thread.media, thread.conversation, thread.teamWork],
  );
  const hasVisualAids = Boolean(visualAids.proposed || visualAids.asBuilt);
  const canShowOverview = conversation.id === thread.id && (milestones.length > 0 || hasVisualAids);
  const defaultSurfaceMode: "overview" | "timeline" = canShowOverview ? "overview" : "timeline";
  const surfaceMode: "overview" | "timeline" = !canShowOverview
    ? "timeline"
    : surfaceOverride?.id === conversation.id
      ? surfaceOverride.mode
      : defaultSurfaceMode;
  const setSurfaceMode = useCallback(
    (mode: "overview" | "timeline") => setSurfaceOverride({ id: conversation.id, mode }),
    [conversation.id],
  );
  const mediaById = useMemo(
    () => new Map((thread.media ?? []).filter(Boolean).map(item => [item.id, item])),
    [thread.media],
  );
  const effectiveFilter = conversation.id === thread.id && milestones.length > 0 ? filterMode : "all";
  const displayedMessages = effectiveFilter === "key"
    ? joined.messages.filter(m => Boolean(messageMilestone(m, thread) || m.help?.state === "waiting" || m.claim))
    : joined.messages;
  const displayedEventsRaw = effectiveFilter === "key"
    ? joined.events.filter(isKeyTimelineEvent)
    : joined.events;
  const displayedConversation={messages:displayedMessages};
  // The divider marks the thread's own timeline only, like the start images and previews below.
  const recoveryDivider = conversation.id === thread.id && timed ? recoveryDividerIndex(displayedConversation.messages, thread.teamWork?.recovery) : -1;
  // What happened around the thread (its start, sandboxes, changes, knowledge, questions and people)
  // sits at its time among the thread's own messages; an untimed conversation lists it after them.
  const events = conversation.id === thread.id
    ? timelinePlacements(displayedConversation.messages, displayedEventsRaw)
      .map(placed => timed ? placed : { ...placed, index: displayedConversation.messages.length })
    : [];
  // While the work moves and nothing newer is on the timeline, the sandbox's start line shimmers; once it stops, it is still.
  const workingStart = activity.animate ? trailingSandboxStart(events, displayedConversation.messages.length) : null;
  const eventsAt = (index: number) => events.filter(placed => placed.index === index)
    .map(placed => ({ at: placed.event.at, event: placed.event, node: <TimelineEventLine key={placed.event.key} event={placed.event} working={placed.event.key === workingStart} onOpenArtifact={openDocument} answering={{ threadId: thread.id, command, currentUserId }} /> }));
  // Each app preview the thread's agent declared sits at its time, like the start images.
  const previews = conversation.id === thread.id && effectiveFilter === "all"
    ? previewPlacements(thread.id, timed ? displayedConversation.messages : [], thread.teamWork?.previews)
    : [];
  const previewsAt = (index: number) => previews.filter(placed => placed.index === index)
    .map(placed => ({ at: placed.preview.at, node: <PreviewLine key={`${placed.preview.generation ?? ""}:${placed.preview.port}`} line={placed.line} /> }));
  // The thread's media sit at their attach time, one card per person's burst or walkthrough generation; items a
  // message refers to show under that message. Walkthrough screenshots not moved into media yet show the same way.
  const timedMessages = timed ? displayedConversation.messages : [];
  const allMedia = conversation.id === thread.id ? [
    // A walkthrough item already in `media` shows from there; `screenshots` would show it again.
    ...walkthroughs(thread.id, timedMessages, screenshotsOutsideMedia(thread.teamWork?.screenshots, thread.media))
      .map(placed => ({ index: placed.index, at: placed.at, card: walkthroughCard(placed.walkthrough) })),
    ...mediaCards(timedMessages, thread.media, referencedMedia(displayedConversation.messages),
      [...events.map(placed => placed.event.at), ...previews.map(placed => placed.preview.at)]),
  ] : [];
  const media = effectiveFilter === "key"
    ? allMedia.filter(placed => isKeyMediaCard(placed.card, mediaById))
    : allMedia;
  const screenshotsAt = (index: number) => media.filter(placed => placed.index === index)
    .map(placed => ({ at: placed.at, node: <MediaCard key={placed.card.key} card={placed.card} /> }));
  // Lines, previews and media that share a place among the messages read in the order they happened;
  // four or more system lines in a row fold into one summary (`foldedNodes`).
  const placedAt = (index: number) => foldedNodes(inTimeOrder<{ at?: string | null; node: ReactNode; event?: TimelineEvent }>([...eventsAt(index), ...previewsAt(index), ...screenshotsAt(index)]));
  const messageMedia = (message: { id?: string; mediaIds?: string[] }) => {
    const card = messageMediaCard(message, thread.media);
    return card ? <MediaCard card={card} bare /> : null;
  };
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
  const { view: storedView, setView, draft, setDraft, scrollRef, recordId, setRecordId, initialFiles, keepFiles } =
    useThreadViewState<View>(conversation.id, defaultView);
  // Files for this conversation's next message upload to the thread as they are attached; the
  // finished ones are kept with the draft, so they come back with its text.
  const files = useComposerAttachments({ threadId: thread.id }, conversation.id, initialFiles);
  keepFiles(files.uploaded);
  // The conversation's reserved message and its accepted messages show until the read holds their copy.
  const outboxScope = reservationName(thread.id, conversation.id);
  const outbox = useSyncExternalStore(
    useCallback((listener: () => void) => threadMessages.subscribe(outboxScope, listener), [outboxScope]),
    () => threadMessages.snapshot(outboxScope),
  );
  const bubbles = pendingBubbles(outbox, conversation.messages, currentUserId);
  const overviewScrollRef = useRef<HTMLDivElement>(null);
  useScrollbarSize(scrollRef);
  useScrollbarSize(overviewScrollRef);
  const timelineEntryCount = joined.messages.length + joined.events.length + allMedia.length;
  // The conversation reads like a chat: it opens at the latest and follows new activity only while the
  // reader is at the bottom; anything arriving while they read further up waits behind the jump button.
  // Overview uses its own mounted scroll container so switching tabs never snaps scroll or remounts visuals.
  const latestMessage = displayedConversation.messages.at(-1);
  const follow = useFollowLatest(scrollRef, {
    resetKey: `${conversation.id}:${effectiveFilter}`,
    activity: [displayedConversation.messages.length, latestMessage?.id ?? latestMessage?.at ?? "", events.length, previews.length, media.length].join(":"),
  });
  useLayoutEffect(() => {
    if (overviewScrollRef.current) {
      overviewScrollRef.current.scrollTop = 0;
    }
  }, [conversation.id]);
  const messageListRef = useRef<HTMLDivElement>(null);
  const messageWindow = useVirtualWindow({
    count: displayedConversation.messages.length,
    threshold: 50,
    estimateRowHeight: 120,
    overscan: 10,
    containerRef: messageListRef,
    resetKey: `${conversation.id}:${effectiveFilter}`,
    initialAnchor: "bottom",
    // While following the latest message, the follow logic owns the scroll (and its smooth jump).
    preserveAnchor: () => !follow.pinned.current,
  });
  // One object per jump, so a second jump to the same message is a new one.
  const [jumped, setJumped] = useState<{ messageId: string } | null>(null);
  const pendingJumpRef = useRef<MilestoneTarget | null>(null);
  useEffect(() => {
    if (!jumped) return;
    // A keyboard or screen reader goes on from the message a jump showed; a person who is typing keeps their field.
    if (!document.activeElement?.matches("input, textarea, [contenteditable]")) document.getElementById(jumped.messageId)?.focus({ preventScroll: true });
    const timer = window.setTimeout(() => setJumped(null), 1800);
    return () => window.clearTimeout(timer);
  }, [jumped]);
  // A refused message's text and files go back to the field, also when it was refused while
  // elsewhere; its reason stays in the outbox (`outbox.refusal`) for every visit until the next Send.
  useMountEffect(() => {
    const restore = () => {
      const returned = threadMessages.takeReturned(outboxScope);
      if (!returned) return;
      setDraft(current => joinDrafts(returned.text, current));
      files.restore(returned.attachments);
      setComposerError(null);
    };
    restore();
    return threadMessages.subscribe(outboxScope, restore);
  });
  // Stopping needs `execute` (as accepting a preview needs `approve`); without it, Send stays Send.
  // Moving work with an empty draft turns Send into Stop only in the thread's own conversation,
  // where typed text steers the delivery agent; discussions and documents send to Chief and keep
  // Send, so there (as for stoppable work that is not moving) the stop is in the thread header menu.
  const stoppable = thread.permissions?.execute === true && canStop(thread.teamWork);
  const ownConversation = conversation.id === thread.id;
  const offeredStop: StopSurface | null = !stoppable ? null
    : activity.animate && ownConversation ? (!draft.trim() && files.items.length === 0 ? "composer" : null)
    : "header";
  const workActions = useTeamWorkActions(command, offeredStop, stoppable);
  // An open confirmation keeps its stop where it was opened (see useTeamWorkActions).
  const stopSurface = workActions.stopSurface;
  const toChief = messagesReachChief(thread.teamWork);
  // Chief cannot answer a delivery question, so the composer points to the answer box.
  const hasQuestionForViewer = thread.teamWork?.state !== "stopped" && thread.teamWork?.state !== "failed"
    && (thread.teamWork?.questions ?? []).some(question => question.answer == null && question.respondentId === currentUserId);
  // The browser API stores the message before refusing files for the delivery agent,
  // so the composer offers no files
  // while the message would reach that agent: a message about the thread itself (the server reads
  // no `resourceId` then, see `onMessage` in App.tsx), not a discussion's or a document's.
  const agentTakes = conversationResource(conversation) === thread.id && deliveryAgentTakes(thread.teamWork);
  const view = normalizeThreadView(storedView, thread.revision) as View;
  useEffect(() => { if (storedView !== view) setView(view); }, [storedView, view, setView]);
  useEffect(() => {
    if (selectedRecordId) {
      // A document opened from elsewhere (a pin, a link) opens in the thread's side panel.
      setRecordId(selectedRecordId);
      setArtifactBrowsing(false);
      setView(conversation.object ? defaultView : "artifacts");
    }
  }, [selectedRecordId]);
  const [artifactBrowsing, setArtifactBrowsing] = useState(false);
  const [artifactToolbar, setArtifactToolbar] = useState<HTMLDivElement | null>(null);
  useEffect(() => {
    setArtifactBrowsing(false);
  }, [navigationKey]);
  const actor = currentUserId;
  const [pending,setPending] = useState(false);
  // The composer's own error: an expired session, or a mention that does not fit. The composer
  // shows it, else the last refusal's reason (`outbox.refusal`); both last until the next Send,
  // and the mention error also ends at the next edit, since the input it rejected was the choice,
  // not the text.
  const [composerError,setComposerError] = useState<{ message: string; untilEdit?: boolean } | null>(null);
  useEffect(() => {
    const kept = takeExpiredDraft(sessionStorage, apiSession()?.user.id, conversation.id);
    if (kept) setDraft(kept);
  }, [conversation.id]);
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
  // Arrow keys move the active option past the picker's scroll edge; keep it in view.
  useLayoutEffect(() => {
    if (mentionOpen) document.getElementById(`mention-option-${activeMention}`)?.scrollIntoView({ block: "nearest" });
  }, [mentionOpen, activeMention]);
  function chooseMention(index: number) {
    if (index === matches.length) {
      pendingMention.current = query;
      setPeopleAddRequest((value) => value + 1);
      setMentionDismissed(true);
      navigate("people");
      return;
    }
    if (!query) return;
    const next = insertMention(draft, query, matches[index].name.trim().replace(/\s+/g, " "));
    if (next.text.length > 4000) {
      setComposerError({ message: "The message is too long to add this mention. Shorten the message.", untilEdit: true });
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
  const runThreadAction = useThreadAction();
  const [destination, setDestination] = useState("ChatGPT");
  const heading = useRef<HTMLHeadingElement>(null);
  const closePage = useRef<HTMLButtonElement>(null);
  const openWork = useRef<HTMLButtonElement>(null);
  const stacked = useStackedPanes();
  const [drawerReady, setDrawerReady] = useState(false);
  useEffect(() => { setDrawerReady(true); }, []);
  // Desktop starts with work visible, then remembers how this viewer last left it.
  // Stacked panes cover the chat, so a phone never opens it by itself and never records it.
  const panelViewer = apiSession()?.user.id;
  const panelChanged = useRef(false);
  useLayoutEffect(() => {
    panelChanged.current = false;
    if (conversation.object) return;
    if (selectedRecordId) { setArtifactBrowsing(false); setView("artifacts"); return; }
    if (stacked) { setView("conversation"); return; }
    const open = readPanelOpen(browserStorage(), panelViewer);
    if (open !== false && view === "conversation") { setArtifactBrowsing(true); setView("artifacts"); }
    if (open === false && view !== "conversation") setView("conversation");
  }, [conversation.id]);
  useEffect(() => {
    // The first pass shows the panel as remembered; only what the viewer does next is recorded.
    if (!panelChanged.current) { panelChanged.current = true; return; }
    if (!stacked && !conversation.object) writePanelOpen(browserStorage(), panelViewer, view !== "conversation");
  }, [view]);
  // On a phone, work opens over the mounted conversation in a modal drawer.
  const pageCoversChat = stacked && view !== "conversation";
  const panelRecordId = view === "artifacts" && !artifactBrowsing
    ? recordId || (conversation.object?.kind === "artifact" ? conversation.object.recordId : undefined)
    : undefined;
  usePageScrollReset(view);
  useEffect(() => {
    if (view === "conversation" && pendingCaret.current !== null) {
      composer.current?.focus();
      composer.current?.setSelectionRange(
        pendingCaret.current,
        pendingCaret.current,
      );
      pendingCaret.current = null;
    } else if (!stacked) heading.current?.focus({ preventScroll: true });
  }, [view]);
  function navigate(next: View) {
    if (next === "conversation") {

      if (pendingMention.current) {
        pendingMention.current = null;
        setMentionDismissed(false);
      }
    }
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
  /** Opens a thread document in the side panel, in place of the list: the timeline stays beside it, and its
   * close returns to the list. A phone shows the same document full width over the conversation. */
  function openDocument(id: string) {
    setArtifactBrowsing(false);
    setRecordId(id);
    setView("artifacts");
  }
  const executeJump = useCallback((target: MilestoneTarget) => {
    if (target.type === "artifact") {
      openDocument(target.artifactId);
      return;
    }
    if (stacked) navigate("conversation");
    // Unpin follow-latest BEFORE programmatic scrolling so ResizeObserver does not snap back to the bottom.
    follow.unpin();

    const targetIndex = resolveMilestoneMessageIndex(target, displayedConversation.messages);
    const targetMessageId = target.type === "message"
      ? target.id
      : targetIndex >= 0
        ? displayedConversation.messages[targetIndex]?.id ?? null
        : null;
    if (targetMessageId) setJumped({ messageId: targetMessageId });

    if (messageWindow.virtualized && targetIndex >= 0) {
      messageWindow.scrollToIndex(targetIndex);
      return;
    }

    const scroller = scrollRef.current;
    const element = (target.type === "message" && target.id ? document.getElementById(target.id) : null)
      ?? (target.type === "media" && target.cardKey ? scroller?.querySelector<HTMLElement>(`[data-media-card="${CSS.escape(target.cardKey)}"]`) : null)
      ?? (targetIndex >= 0 ? scroller?.querySelector<HTMLElement>(`[data-message-index="${targetIndex}"]`) : null);
    // At once: a glide starts at the latest, where a row that grows meanwhile makes the reader follow it again.
    element?.scrollIntoView({ behavior: "instant", block: "center" });
  }, [displayedConversation.messages, follow, messageWindow, scrollRef, stacked]);

  const jumpToTarget = useCallback((target: MilestoneTarget) => {
    if (target.type === "artifact") {
      openDocument(target.artifactId);
      return;
    }
    if (target.type === "change" && target.href) {
      navigateUrl(target.href);
      return;
    }
    if (surfaceMode === "overview") {
      pendingJumpRef.current = target;
      if (effectiveFilter === "key") setFilterMode("all");
      setSurfaceMode("timeline");
      return;
    }
    // If the target message is hidden by the Key events filter, switch to All first and jump after commit.
    if (effectiveFilter === "key" && target.type === "message" && !displayedConversation.messages.some(m => m.id === target.id)) {
      pendingJumpRef.current = target;
      setFilterMode("all");
      return;
    }
    executeJump(target);
  }, [displayedConversation.messages, effectiveFilter, executeJump, setSurfaceMode, surfaceMode]);

  useEffect(() => {
    if (!pendingJumpRef.current || surfaceMode !== "timeline") return;
    // A render before the frame cancels it and starts another, so the target is taken only by the frame that runs.
    const frame = window.requestAnimationFrame(() => {
      const target = pendingJumpRef.current;
      pendingJumpRef.current = null;
      if (target) executeJump(target);
    });
    return () => window.cancelAnimationFrame(frame);
  }, [surfaceMode, effectiveFilter, executeJump]);
  /** Retry of a stored message Chief did not receive. A definite failure toasts under its own id,
   * which the next good Retry dismisses; an uncertain one says so at its Retry row (`retryUncertain`,
   * keyed by its operation) until the next Retry or delivery removes the row; an expired session
   * says so in the composer. */
  const [retryUncertain, setRetryUncertain] = useState<{ operationId: string; message: string } | null>(null);
  async function retry(message: UndeliveredMessage) {
    if(pending)return;
    setPending(true);
    setRetryUncertain(null);
    const taken = expectMessage();
    await runAction(async () => {
      await onRetryMessage(message);
      taken();
    }, {
      toastId: "thread:retry-delivery",
      onUncertain: sentence => setRetryUncertain({ operationId: message.operationId, message: sentence }),
      describe: failure => {
        if (isSessionExpired(failure)) setComposerError({ message: SESSION_EXPIRED_MESSAGE });
        return isSessionExpired(failure) ? null : userMessage(failure);
      },
    });
    setPending(false);
  }
  // The field as typed now, for a failure that arrives after the person typed again.
  const latestDraft = useRef(draft);
  latestDraft.current = draft;
  /** A failed send or resend: an expired session keeps the message for after sign-in and says so
   * in the composer. A refusal comes back to the field through the outbox with its reason, a
   * stored message shows its notice under its bubble, and an unconfirmed one its Retry row. */
  function failed(error: unknown, sentText: string) {
    if (!isSessionExpired(error)) return;
    // The sign-in screen replaces this page; keep the message, and what was typed since, for after sign-in.
    keepDraftForSignIn(sessionStorage, apiSession()?.user.id, conversation.id, joinDrafts(sentText, latestDraft.current));
    setComposerError({ message: SESSION_EXPIRED_MESSAGE });
  }
  /** Delivery starts through Chief: the one action of an empty artifacts list asks for it in the composer, for the person to send. */
  function startDelivery() {
    setDraft(current => current.trim() ? current : START_DELIVERY);
    requestAnimationFrame(() => {
      const field = composer.current;
      field?.focus();
      field?.setSelectionRange(field.value.length, field.value.length);
    });
  }
  /**
   * Comments reach thread followers. During delivery, members with permission to steer
   * can guide the build directly or send a specific comment from their own agent.
   */
  const commenting = ownConversation;
  const steering = commenting && thread.permissions?.execute === true
    && (thread.teamWork?.state === "running" || thread.teamWork?.state === "queued");
  const agentComments = new Map(thread.conversation?.filter(entry =>
    entry.kind === "comment" && entry.by?.memberId === currentUserId && entry.data?.agentComment
    && entry.body?.trim()
  ).map(entry => [`entry:${entry.entryId}`, entry]));
  const [sendingComment, setSendingComment] = useState<string | null>(null);
  async function sendToBuild(entryId: string) {
    setSendingComment(entryId);
    try {
      await runThreadAction(() => command("steer_comment", { entryId }), { toastId: `thread:steer:${entryId}` });
    } finally {
      setSendingComment(null);
    }
  }
  /** What a comment shows: images and short videos, as thread media. */
  const COMMENT_MEDIA = "image/png,image/jpeg,image/gif,image/webp,video/mp4,video/webm";
  const [commentSending, setCommentSending] = useState(false);
  const [commentMilestone, setCommentMilestone] = useState<ExplicitCommentMilestone | null>(null);
  // The field stays open while a comment is posted. This is the text on its way for as long as the field
  // still starts with it; null once the person changed or cleared it, so what they typed instead is theirs.
  const postedDraft = useRef<string | null>(null);
  if (postedDraft.current !== null && !draft.startsWith(postedDraft.current)) postedDraft.current = null;
  const latestFiles = useRef(files.items);
  latestFiles.current = files.items;
  function sendComment() {
    const text = draft.trim();
    const uploaded = files.uploaded;
    if (uploaded.some(file => !file.media)) {
      setComposerError({ message: "A comment shows images and short videos. Remove the other files." });
      return;
    }
    if ((!text && !uploaded.length) || commentSending) return;
    setCommentSending(true);
    const payload: Record<string, unknown> = { text, mediaIds: uploaded.map(file => file.id) };
    if (commentMilestone) payload.milestone = commentMilestone;
    const postedFiles = files.items;
    postedDraft.current = draft.trimEnd();
    command("comment", payload)
      .then(() => {
        const posted = postedDraft.current;
        postedDraft.current = null;
        // Only what was posted leaves: text typed and files added during the wait are the next comment.
        flushSync(() => {
          if (posted !== null) setDraft(current => current.startsWith(posted) ? current.slice(posted.length).trimStart() : current);
          for (const file of postedFiles) files.remove(file.key);
          setCommentMilestone(null);
          setComposerError(null);
        });
        follow.jumpToLatest("instant");
      })
      .catch(error => {
        const inField = postedDraft.current !== null;
        postedDraft.current = null;
        failed(error, inField ? "" : text);
        if (isSessionExpired(error)) return;
        // A refused comment comes back before what was typed in its place, and so do its files.
        if (!inField) setDraft(current => joinDrafts(text, current));
        const missing = uploaded.filter(file => !latestFiles.current.some(item => item.id === file.id));
        if (missing.length) files.restore(missing);
        setComposerError({ message: userMessage(error) });
      })
      .finally(() => setCommentSending(false));
  }
  // The message joins the list and the field empties in the same commit; the server answers later.
  function send() {
    if (commenting) return sendComment();
    const text = draft;
    if (agentTakes && files.uploaded.length) {
      // Files stay in the field, where they can be removed, instead of being stored and refused.
      setComposerError({ message: AGENT_TAKES_TEXT_ONLY });
      return;
    }
    const taken = expectMessage();
    const sent = onMessage(text, files.uploaded);
    if (!sent) return;
    flushSync(() => {
      setDraft("");
      files.clear();
      setComposerError(null);
    });
    follow.jumpToLatest("instant");
    sent.then(taken, error => failed(error, unsent(error, text.trim())));
  }
  /** What goes back to the field for after sign-in: nothing once the message is in the thread. */
  const unsent = (error: unknown, text: string) => error instanceof ApiError && error.stored ? "" : text;
  function resend() {
    const sentText = outbox.reserved?.value.payload.text ?? "";
    const taken = expectMessage();
    onResend()?.then(taken, error => failed(error, unsent(error, sentText)));
  }
  // A pending message reads as its stored copy will: "You", mentions marked. `ownName` groups it with stored messages.
  const ownName = thread.members.find(member => member.id === currentUserId)?.name ?? apiSession()?.user.name ?? "You";
  const mentionText = (text: string) => mentionSegments(text, thread.members).map(
    (part: { text: string; mention: boolean }, partIndex: number) =>
      part.mention ? <span className="member-mention" key={partIndex}>{part.text}</span> : part.text,
  );
  function renderMessageText(message: (typeof displayedConversation.messages)[number]) {
    const { text, assistant, exchange } = message;
    const analysis = ownConversation && message.id === thread.messages[0]?.id
      ? signalsOpeningSummary(message)
      : null;
    if (analysis) {
      return <div className="grid gap-1">
        <div>{mentionText(analysis)}</div>
        <EvidenceDisclosure label="Details">
          <div>{mentionText(text)}</div>
        </EvidenceDisclosure>
      </div>;
    }
    if (!assistant && !exchange) return mentionText(text);

    const body = <MarkdownView compact frontmatter={false} content={text} />;
    return assistant ? body : <ClampedText>{body}</ClampedText>;
  }
  const transcript = displayedConversation.messages
    .map((m) => {
      const source = m.sourceId
        ? conversations.find((node) => node.id === m.sourceId)?.title
        : m.author;
      const names = (m.attachments ?? []).map((file) => `[file: ${file.name}]`);
      return `${source || m.author}: ${[m.text, ...names].filter(Boolean).join("\n")}`;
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
  /** Copies the thread for an assistant; a refused clipboard says so and shows the text to select. */
  async function copy() {
    const outcome = await runAction(() => navigator.clipboard.writeText(context), {
      toastId: "assistant:copy",
      describe: () => "Clipboard unavailable. Select and copy the context below.",
      success: { id: "assistant:copied", message: () => "Prompt copied." },
    });
    if (outcome !== "ok") navigate("handoff");
  }
  async function removeParticipant(userId: string) {
    return await runThreadAction(async () => { await command("remove_participant", { userId }); }, { toastId: "thread:remove-participant" }) === "ok";
  }
  async function invite(userId: string) {
    let updated: ThreadDetail | undefined;
    if (await runThreadAction(async () => { updated = await command("add_participant", {userId,role:"member"}); }, { toastId: "thread:add-participant" }) !== "ok") return false;
    const added = updated!.members.find((member:{id:string})=>member.id===userId);
    const insertion = pendingMention.current && added ? insertMention(draft,pendingMention.current,added.name) : null;
    if(insertion){setDraft(insertion.text);setCursor(insertion.cursor);pendingCaret.current=insertion.cursor;navigate("conversation");setMentionDismissed(true);}
    return true;
  }
  /** The thread's work lives in its panel, apart from the conversation. */
  const threadWork = (panel: boolean, adding?: { initiallyOpen: boolean }) => <ThreadWork thread={thread} panel={panel} view={view === "people" ? "people" : "artifacts"} working={activity.animate}
    onOpenArtifact={openDocument}
    onOpenGuidance={openDocument}
    onOpenRelease={thread.revision > 0 ? () => navigate("release") : undefined}
    // The composer posts comments now, so it no longer carries a request to Chief to start delivery.
    onStartDelivery={undefined}
    adding={{ orgId: thread.orgId, onAdd: invite, onRemove: thread.permissions?.manage_access ? removeParticipant : undefined, initiallyOpen: adding?.initiallyOpen ?? false }} />;
  const pageTitle =
    view === "evidence" ? "Evidence" : view === "prototype"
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
                  : "Activity";
  const closeWork = <Button
    ref={closePage} variant="ghost" size="icon-sm" className="relative"
    aria-label={stacked && needsYou ? "Close page: Needs you" : "Close page"} title="Close page"
    onClick={() => navigate("conversation")}
  >
    <X size={16} />
    {stacked && needsYou && <span className="absolute top-0.5 right-0.5 size-2 rounded-full bg-foreground" aria-hidden="true" />}
  </Button>;
  const workBody = <>
          {pageCoversChat && <UncertainLines className="thread-uncertain mb-3" />}
          {view === "evidence" && <PageContent><ThreadEvidence key={thread.id} thread={thread} /></PageContent>}
          {view === "journey" && (
            <PageContent>
            <Journey
              showHeading={false}
              thread={thread}
              onOpenArtifact={openDocument}
              onJumpToTarget={jumpToTarget}
            />
            </PageContent>
          )}
          {view === "artifacts" && (
            <ThreadArtifacts
              list={<PageContent>{threadWork(true)}</PageContent>}
              toolbar={artifactToolbar}
              thread={thread}
              browsing={artifactBrowsing}
              selectedRecordId={panelRecordId}
              onOpenRecord={openDocument}
              onCloseDocument={() => {
                setArtifactBrowsing(true);
                if (threadRoute(effectiveHash()).doc) {
                  navigateUrl(threadUrl({ thread: thread.id }), { replace: true });
                }
              }}
              command={command} currentUserId={currentUserId}
            />
          )}
          {view === "context" && (
            <PageContent>
            <ContextPanel showHeading={false} thread={thread} command={command} currentUserId={currentUserId} />
            </PageContent>
          )}
          {thread.revision > 0 && (
            <section
              hidden={view !== "prototype"}
              className="focused-artifact"
              aria-label="Prototype preview"
            >
              <PrototypePanel thread={thread} command={command} currentUserId={currentUserId} />
            </section>
          )}
          {view === "release" && (
            <PageContent>
            <ReleaseReview
              toolbar={artifactToolbar}
              onOpenArtifact={openDocument}
              onFollowUp={(text) =>
                onCreateChild(
                  text.slice(0, 85),
                  `Observation from release v${thread.revision}:\n${text}\n\nDecide what to improve next.`,
                )
              }
              thread={thread}
              command={command} currentUserId={currentUserId}
            />
            </PageContent>
          )}
          {view === "people" && (
            <PageContent key={peopleAddRequest}>{threadWork(true, { initiallyOpen: peopleAddRequest > 0 })}</PageContent>
          )}
          {view === "handoff" && (
            <PageContent>
            <section className="handoff-card mx-auto w-full">
              <PanelContentHeader title="Use in your assistant" />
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
                onChange={setDestination}
              />
              <textarea
                aria-label="Assistant handoff context"
                readOnly
                value={context}
              />
              <Button onClick={copy}>Copy for {destination}</Button>
            </section>
            </PageContent>
          )}
  </>;
  const workPage = panelRecordId ? workBody : <div className="thread-work-tabs flex min-h-0 flex-1 flex-col"><PageTabs<View> variant="tabs" fill scrollable ariaLabel="Thread work" value={view}
    onChange={next => { setPeopleAddRequest(0); navigate(next); }}
    actions={<><div className="artifact-toolbar-slot" ref={setArtifactToolbar} /><PinButton pinned={pinned} onClick={togglePin} />{closeWork}</>}
    items={[
      { value: "artifacts", label: "Artifacts" },
      { value: "people", label: "People" },
      { value: "context", label: "Links" },
      { value: "journey", label: "Activity" },
      ...(thread.projectId && (thread.teamWork?.sourceChanges?.length || thread.media?.length) ? [{ value: "evidence" as const, label: "Evidence" }] : []),
      ...(thread.revision > 0 ? [{ value: "prototype" as const, label: "Prototype" }, { value: "release" as const, label: "Release" }] : []),
      ...(view === "handoff" ? [{ value: "handoff" as const, label: "Assistant context" }] : []),
    ]}
  >
    <div className="thread-work-body flex min-h-0 flex-1 flex-col overflow-auto">{workBody}</div>
  </PageTabs></div>;

  const threadContext = useMemo(
    () => (conversation.id === thread.id ? deriveThreadContext(thread, projects) : null),
    [conversation.id, thread, projects],
  );
  const headerMetaParts = useMemo(
    () =>
      threadContext
        ? ([
            threadContext.starter ? `By ${threadContext.starter}` : null,
            threadContext.originLabel,
            threadContext.updatedAt ? `Updated ${shortDate(threadContext.updatedAt)}` : null,
          ].filter(Boolean) as string[])
        : [],
    [threadContext],
  );
  const matchesActiveProject = Boolean(
    thread.projectId && activeProjectId && thread.projectId === activeProjectId,
  );
  const hasHeaderMeta = Boolean(threadContext?.projectName || headerMetaParts.length > 0);
  const hasDesktopHeaderMeta = Boolean(
    (threadContext?.projectName && !matchesActiveProject) || headerMetaParts.length > 0,
  );

  const threadViewTabs = canShowOverview ? (
    <div
      role="tablist"
      aria-label="Thread view"
      data-thread-view
      className="inline-flex shrink-0 items-center gap-0.5 rounded-pill border border-border bg-surface-subtle p-0.5"
    >
      <button
        type="button"
        role="tab"
        data-thread-view-tab="overview"
        aria-selected={surfaceMode === "overview"}
        onClick={() => setSurfaceMode("overview")}
        className={
          surfaceMode === "overview"
            ? "h-6 rounded-pill bg-surface-panel px-2.5 text-xs font-medium whitespace-nowrap text-foreground shadow-xs transition-colors"
            : "h-6 rounded-pill px-2.5 text-xs font-medium whitespace-nowrap text-muted-foreground transition-colors hover:text-foreground"
        }
      >
        Overview
      </button>
      <button
        type="button"
        role="tab"
        data-thread-view-tab="timeline"
        aria-selected={surfaceMode === "timeline"}
        onClick={() => setSurfaceMode("timeline")}
        className={
          surfaceMode === "timeline"
            ? "inline-flex h-6 items-center gap-1.5 rounded-pill bg-surface-panel px-2.5 text-xs font-medium whitespace-nowrap text-foreground shadow-xs transition-colors"
            : "inline-flex h-6 items-center gap-1.5 rounded-pill px-2.5 text-xs font-medium whitespace-nowrap text-muted-foreground transition-colors hover:text-foreground"
        }
      >
        <span>Full timeline</span>
        <span className="rounded-pill bg-secondary px-1.5 py-0.5 text-label leading-none text-muted-foreground tabular-nums">
          {timelineEntryCount}
        </span>
      </button>
    </div>
  ) : null;

  const headerRow2 = (threadViewTabs || hasHeaderMeta) ? (
    <div
      data-thread-header-row2
      className="mt-2.5 flex flex-wrap items-center gap-x-3 gap-y-1.5 pb-1 text-xs text-muted-foreground"
    >
      {threadViewTabs}
      {threadViewTabs && hasHeaderMeta && (
        <span
          aria-hidden="true"
          data-thread-header-separator
          className={cn(
            "hidden h-3.5 w-px shrink-0 bg-border sm:inline-block",
            !hasDesktopHeaderMeta && "lg:hidden",
          )}
        />
      )}
      {hasHeaderMeta && (
        <div
          className={cn(
            "flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1",
            !hasDesktopHeaderMeta && "lg:hidden",
          )}
        >
          {threadContext?.projectName && (
            <span
              data-thread-project-chip
              title={threadContext.projectName}
              className={cn(
                "max-w-full truncate max-sm:line-clamp-2 max-sm:whitespace-normal max-sm:break-words rounded-pill border border-border bg-surface-subtle px-2 py-0.5 text-xs font-medium text-secondary-foreground",
                matchesActiveProject && "lg:hidden",
              )}
            >
              {threadContext.projectName}
            </span>
          )}
          {headerMetaParts.map((part, index) => (
            <Fragment key={part}>
              {index > 0 && (
                <span aria-hidden="true" className="text-muted-foreground/60">
                  ·
                </span>
              )}
              <span data-thread-header-meta-part className="whitespace-nowrap">
                {part}
              </span>
            </Fragment>
          ))}
        </div>
      )}
    </div>
  ) : null;

  return (
    <article className="thread-detail flow-detail">
      {/* One layout per viewer, shared by every thread: where the side panel is docked and its size. */}
      <ReorderablePanels
        scope={`thread-panes:viewer:${panelViewer || "anonymous"}`}
        keepSize="page"
        className="workspace-panes"
      >
        <Panel id="chat" label="Chat" minWidth={320} contentWidth="wide" surface="page">
          <PageContent width="conversation" className="conversation-header shrink-0">
          <PageHeader
            title={conversation.title}
            titleRef={heading}
            leading={
              <ThreadBackButton
                current={navigationNodes.find(node => node.id === conversation.id) || conversation}
                nodes={navigationNodes}
                onOpen={onOpenThread}
                flush
              />
            }
            actions={
              <>
                {thread.signalIncidentId && thread.projectId && (
                  <Button variant="outline" size="sm" nativeButton={false}
                    render={<a href={`#${signalsHash("incidents", thread.signalIncidentId, { project: thread.projectId })}`} />}>
                    Open incident
                  </Button>
                )}
                {conversation.id === thread.id && <ThreadClosure threadId={thread.id} orgId={thread.orgId} projectId={thread.projectId}
                  status={thread.teamWork?.attention?.status} canClose={thread.closure?.canClose} command={command} />}
                {stopSurface === "header" && <ThreadActionsMenu actions={workActions} />}
                {view === "conversation" && (
                  <Button
                    variant="ghost"
                    size="icon-sm"
                    ref={openWork}
                    aria-label="Open work panel"
                    title="Open work panel"
                    onClick={() => navigate("artifacts")}
                  >
                    <PanelOpenIcon size={17} aria-hidden="true" />
                  </Button>
                )}
              </>
            }
          >
            {headerRow2}
          </PageHeader>
          {conversation.id === thread.id && <ThreadStanding help={helpWaiting(thread)} holds={activeHolds(thread)} />}
          {conversation.id === thread.id && <RemainingWork items={remainingWork(thread)} />}
          {conversation.id === thread.id && <FollowsFrom from={thread.followsFrom} />}
          {!pageCoversChat && <UncertainLines className="thread-uncertain mb-3" />}
          </PageContent>
          <section className="conversation" aria-label="Conversation">
            <div className="relative flex min-h-0 flex-1 flex-col">
            <div
              ref={scrollRef}
              data-messages-surface="timeline"
              className={surfaceMode === "timeline" ? "messages" : "messages hidden"}
            >
              <PageContent width="conversation">
              {surfaceMode === "timeline" && inbox}
                <>
                  {canShowOverview && (
                    <div
                      data-timeline-bar
                      className="mb-4 flex flex-wrap items-center justify-between gap-2 rounded-panel bg-surface-subtle px-3 py-2 text-xs text-secondary-foreground"
                    >
                      <button
                        type="button"
                        data-back-to-overview
                        onClick={() => setSurfaceMode("overview")}
                        className="font-medium text-foreground underline underline-offset-2 transition-colors hover:text-secondary-foreground"
                      >
                        Back to Overview
                      </button>
                      {milestones.length > 0 && (
                        <div
                          role="group"
                          aria-label="Conversation filter"
                          data-conversation-filter
                          className="inline-flex items-center rounded-pill border border-border bg-surface-panel p-0.5"
                        >
                          <button
                            type="button"
                            data-filter-mode="all"
                            aria-pressed={effectiveFilter === "all"}
                            onClick={() => setFilterMode("all")}
                            className={
                              effectiveFilter === "all"
                                ? "h-6 rounded-pill bg-surface-subtle px-2.5 text-xs font-medium text-foreground transition-colors"
                                : "h-6 rounded-pill px-2.5 text-xs font-medium text-muted-foreground transition-colors hover:text-foreground"
                            }
                          >
                            All
                          </button>
                          <button
                            type="button"
                            data-filter-mode="key"
                            aria-pressed={effectiveFilter === "key"}
                            onClick={() => setFilterMode("key")}
                            className={
                              effectiveFilter === "key"
                                ? "inline-flex h-6 items-center gap-1.5 rounded-pill bg-surface-subtle px-2.5 text-xs font-medium text-foreground transition-colors"
                                : "inline-flex h-6 items-center gap-1.5 rounded-pill px-2.5 text-xs font-medium text-muted-foreground transition-colors hover:text-foreground"
                            }
                          >
                            <span>Key events</span>
                            <span className="rounded-pill bg-secondary px-1.5 text-xs text-muted-foreground tabular-nums">
                              {milestones.length}
                            </span>
                          </button>
                        </div>
                      )}
                    </div>
                  )}
              {conversation.handoff && (conversation.object?.kind !== "artifact"
                ? <p className="mb-5 text-sm whitespace-pre-wrap text-secondary-foreground">{conversation.handoff}</p>
                : panelRecordId !== conversation.object.recordId && <MarkdownView frontmatter={false} omitTitle={conversation.title} content={conversation.handoff} />
              )}
              {(() => {
                const renderTimelineEntry = (m: (typeof displayedConversation.messages)[number], index: number) => {
                  const previous = displayedConversation.messages[index - 1];
                  const agentComment = m.exchange && m.id && agentComments.get(m.id);
                  const sendable = steering && agentComment && !agentComment.data?.steering && agentComment.entryId;
                  // Untimed timelines are unsorted, so they get no separators.
                  const timestamp = timed ? timestampBefore(m.at!, previous?.at) : null;
                  const own = !m.sourceId && (m.authorId ? m.authorId === currentUserId : m.author === "You");
                  const badge = conversation.id === thread.id ? messageMilestone(m, thread) : null;
                  const stableId = m.id ?? (m.deliveryId ? `delivery:${m.deliveryId}` : undefined);
                  const footerContent = badge || m.pickedUp?.length || sendable ? (
                    <div className={m.outgoing ? "flex flex-col items-end gap-1" : "flex flex-col items-start gap-1"}>
                      {badge ? <MilestoneBadge badge={badge} outgoing={!!m.outgoing} /> : null}
                      {m.pickedUp?.length ? <PickupNotes pickups={m.pickedUp} outgoing={!!m.outgoing} /> : null}
                      {sendable && <Button variant="outline" size="xs" disabled={sendingComment !== null} onClick={() => sendToBuild(sendable)}>
                        {sendingComment === sendable ? "Sending…" : "Send to build"}
                      </Button>}
                    </div>
                  ) : undefined;
                  return (
                  <>
                  {placedAt(index)}
                  {index === recoveryDivider && <p className="recovery-divider" role="separator">{recoveryDividerText(thread.teamWork)}</p>}
                  {timestamp && <p className={CHAT_TIMESTAMP} role="separator"><time dateTime={m.at}>{timestamp}</time></p>}
                  <MessageBubble
                    id={stableId}
                    messageIndex={index}
                    highlighted={Boolean(stableId && jumped?.messageId === stableId)}
                    // What a comment or reply is about, as a pill above the bubble.
                    about={m.about || m.help || m.claim ? <>
                      {m.help ? <HelpLabel help={m.help} /> : null}
                      {m.claim ? <ClaimLabel item={m.claim} /> : null}
                      {m.about ? <AboutPill about={m.about} onOpenArtifact={openDocument} /> : null}
                    </> : undefined}
                    footer={footerContent}
                    showAuthor={!!timestamp || !!m.exchange || !sameMessageAuthor(previous, m)}
                    assistant={m.assistant}
                    author={
                      m.sourceId && m.sourceId !== conversation.id
                        ? conversations.find((n) => n.id === m.sourceId)
                            ?.title || "Thread"
                        : agentComment ? "Your agent" : own ? "You" : m.author
                    }
                    outgoing={
                      m.sourceId ? m.sourceId === conversation.id : own
                    }
                    actions={
                      m.text.trim() && !m.exchange ? <ThreadMessageAction
                        currentId={conversation.id}
                        nodes={conversations}
                        text={m.text}
                        onSend={onSend}
                      /> : undefined
                    }
                    attachments={m.attachments?.length || m.mediaIds?.length ? <>
                      {m.attachments?.length ? <MessageAttachments files={m.attachments} /> : null}
                      {messageMedia(m)}
                    </> : undefined}
                  >
                    {m.text.trim() || m.sourceId || m.files?.length ? <>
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
                    {renderMessageText(m)}
                    <ArtifactMessageLinks
                      files={m.files || []}
                      onOpen={openDocument}
                    />
                    </> : undefined}
                  </MessageBubble>
                  {m.undelivered && (outbox.sending && outbox.reserved?.operationId === m.undelivered.operationId
                    ? <p className={WAITING_FOR_CHIEF} role="status">Chief’s workspace is starting. Your message goes out by itself.</p>
                    : <RetryRow sentence="Chief has not received this message." uncertain={retryUncertain?.operationId === m.undelivered.operationId ? retryUncertain.message : undefined} disabled={pending} onRetry={() => void retry(m.undelivered!)} />
                  )}
                  </>
                  );
                };
                if (!messageWindow.virtualized) {
                  return displayedConversation.messages.map((m, index) => (
                    <Fragment key={m.id ?? m.deliveryId ?? index}>{renderTimelineEntry(m, index)}</Fragment>
                  ));
                }
                return (
                  <div ref={messageListRef}>
                    {messageWindow.topPad > 0 && <div aria-hidden="true" style={{ height: messageWindow.topPad }} />}
                    {displayedConversation.messages
                      .slice(messageWindow.start, messageWindow.end)
                      .map((m, offset) => {
                        const index = messageWindow.start + offset;
                        return (
                          <div key={m.id ?? m.deliveryId ?? index} data-virtual-index={index} className={VIRTUAL_ROW}>
                            {renderTimelineEntry(m, index)}
                          </div>
                        );
                      })}
                    {messageWindow.bottomPad > 0 && <div aria-hidden="true" style={{ height: messageWindow.bottomPad }} />}
                  </div>
                );
              })()}
              {placedAt(displayedConversation.messages.length)}
              {conversation.id === thread.id && <ThreadBuildGuide browserOnly={browserOnly} orgId={thread.orgId} status={firstRun} work={thread.teamWork} connectGuideUrl={connectGuideUrl} moving={activity.animate} />}
              {/* Messages on their way are sent now; one separator covers them when the last message is older. */}
              {bubbles.length > 0 && timed && <ChatTimestamp at={new Date().toISOString()} previousAt={displayedConversation.messages.at(-1)?.at} />}
              {bubbles.map((message, index) => (
                <Fragment key={`pending:${message.operationId}`}>
                  <MessageBubble
                    showAuthor={!sameMessageAuthor(index ? { author: ownName } : displayedConversation.messages.at(-1), { author: ownName })}
                    author="You"
                    outgoing
                    attachments={message.attachments.length ? <MessageAttachments files={message.attachments} /> : undefined}
                  >
                    {message.text ? mentionText(message.text) : undefined}
                  </MessageBubble>
                  {message.state === "unconfirmed" && (
                    <RetryRow sentence={`${PRODUCT_NAME} has not confirmed this message.`} disabled={outbox.sending} onRetry={resend} />
                  )}
                  {/* Stored but not delivered: the answer's sentence until the read's own Retry row takes over. */}
                  {message.notice && <p className={UNDELIVERED} role="status">{message.notice}</p>}
                </Fragment>
              ))}
              <FailedTurn message={failedTurn} refusedKey={refusedKey} conversationId={agentId} threadFailed={ownConversation && thread.teamWork?.state === "failed"} />
              <ModelFallbackAsk conversationId={agentId} reason={failedReason} reasonSentence={failedTurn} />
              {agentRefusal && <p role="alert">{agentRefusal}</p>}
              {/* The thread's own timeline shows its questions in place; a discussion lists them here. */}
              {!ownConversation && <ThreadQuestions work={thread.teamWork} members={thread.members} answering={{ threadId: thread.id, command, currentUserId }} />}
              {(conversation.parentId === null || conversation.object?.kind === "prototype") && <LifecycleQuestions thread={thread} command={command} currentUserId={currentUserId} />}
                </>
              </PageContent>
            </div>
            {canShowOverview && (
              <div
                ref={overviewScrollRef}
                data-messages-surface="overview"
                className={surfaceMode === "overview" ? "overview-scroll" : "overview-scroll hidden"}
              >
                <PageContent width="conversation">
                  {surfaceMode === "overview" && inbox}
                  <ThreadOverview
                    key={thread.id}
                    thread={thread}
                    projects={projects}
                    milestones={milestones}
                    onSelectMilestone={jumpToTarget}
                    onOpenArtifact={openDocument}
                  />
                  {surfaceMode === "overview" && bubbles.map((message, index) => (
                    <Fragment key={`pending:${message.operationId}`}>
                      <MessageBubble
                        showAuthor={index === 0}
                        author="You"
                        outgoing
                        attachments={message.attachments.length ? <MessageAttachments files={message.attachments} /> : undefined}
                      >
                        {message.text ? mentionText(message.text) : undefined}
                      </MessageBubble>
                      {message.state === "unconfirmed" && (
                        <RetryRow sentence={`${PRODUCT_NAME} has not confirmed this message.`} disabled={outbox.sending} onRetry={resend} />
                      )}
                      {message.notice && <p className={UNDELIVERED} role="status">{message.notice}</p>}
                    </Fragment>
                  ))}
                  {surfaceMode === "overview" && <FailedTurn message={failedTurn} refusedKey={refusedKey} conversationId={agentId} threadFailed={ownConversation && thread.teamWork?.state === "failed"} />}
                  {surfaceMode === "overview" && <ModelFallbackAsk conversationId={agentId} reason={failedReason} reasonSentence={failedTurn} />}
                  {surfaceMode === "overview" && agentRefusal && <p role="alert">{agentRefusal}</p>}
                </PageContent>
              </div>
            )}
            {surfaceMode === "timeline" && <JumpToLatest visible={follow.away} unseen={follow.unseen} onJump={() => follow.jumpToLatest()} />}
            </div>
            <PageContent width="conversation" className="conversation-composer shrink-0">
            {/* Ended work's status is the timeline's last delivery line, so the bar shows only live or waiting work. */}
            {!(ownConversation && workEnded(thread.teamWork, activity.animate)) && <ThreadActivityIndicator {...activity} surface="conversation" work={thread.teamWork} />}
            <ChatComposer
              liftToasts
              onFiles={commenting || !agentTakes ? files.attach : undefined}
              accept={commenting ? COMMENT_MEDIA : undefined}
              uploadLabel={commenting ? "Add images or video" : undefined}
              attachments={<ComposerAttachments items={files.items} onRemove={files.remove} />}
              controls={commenting ? (
                <ComposerMilestonePicker
                  value={commentMilestone}
                  onChange={setCommentMilestone}
                  disabled={pending || commentSending}
                />
              ) : undefined}
              canSubmitEmpty={files.items.length > 0 && files.canSend(draft)}
              submitDisabled={files.busy || !!outbox.reserved || commentSending}
              submitLabel={commentSending ? "Posting…" : commenting ? "Post comment" : outbox.sending ? "Sending…" : undefined}
              stopAction={stopSurface === "composer" ? {
                disabled: workActions.stopping,
                confirming: workActions.confirmingStop,
                onConfirmingChange: confirming => confirming ? workActions.requestStop() : workActions.cancelStop(),
                confirmation: <WorkStopConfirmation actions={workActions} />,
              } : undefined}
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
              value={draft}
              error={composerError?.message ?? outbox.refusal ?? undefined}
              label={commenting ? "Comment on the thread" : "Message the thread"}
              hint={steering ? "Comments guide the running build. Mention a teammate to speak to them only." : !commenting && toChief ? (hasQuestionForViewer ? "Chief cannot answer the open question. Use its Answer box." : THREAD_WORDS.askHelp) : undefined}
              textareaRef={composer}
              onSubmit={send}
              onWriting={commenting || agentTakes ? undefined : () => wakeForThread(thread.id)}
              disabled={pending}
              textareaProps={{
                role: "combobox",
                "aria-expanded": mentionOpen,
                "aria-autocomplete": "list",
                "aria-controls": mentionOpen ? "mention-options" : undefined,
                "aria-activedescendant": mentionOpen
                  ? `mention-option-${activeMention}`
                  : undefined,
                placeholder: commenting
                  ? steering ? "Comment to guide the build" : "Leave a comment"
                  : toChief
                  ? "Message Chief…"
                  : thread.phase === "discovery"
                    ? "What should we build?"
                    : ["building", "released"].includes(thread.phase)
                      ? "Message the thread…"
                      : "What would you change?",
                maxLength: 4000,
                onChange: (event) => {
                  setDraft(event.target.value);
                  if (composerError?.untilEdit) setComposerError(null);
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
                  if (!mentionOpen) return;
                  handleListboxKey(event, {
                    count: matches.length + 1,
                    active: activeMention,
                    onActive: setMentionIndex,
                    onChoose: chooseMention,
                    onDismiss: () => setMentionDismissed(true),
                  });
                },
              }}
              suggestions={
                mentionOpen && (
                  <div
                    className="overlay-surface mention-picker"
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
                          className="overlay-item"
                          aria-selected={activeMention === index}
                          id={`mention-option-${index}`}
                          key={member.id}
                          onMouseDown={(event) => event.preventDefault()}
                          onClick={() => chooseMention(index)}
                        >
                          <span className="overlay-item-label">{member.name}</span>
                          <small>{member.role}</small>
                        </button>
                      ),
                    )}
                    {!matches.length && <div role="option" aria-disabled="true" aria-selected={false} className="overlay-item">No matching people</div>}
                    <button
                      type="button"
                      role="option"
                      className="overlay-item"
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
            </PageContent>
          </section>
        </Panel>
        <Panel
          id="page"
          label={pageTitle}
          minWidth={320}
          minHeight={240}
          hidden={stacked || view === "conversation"}
        >
          {!stacked && workPage}
        </Panel>
      </ReorderablePanels>
      {stacked && <WorkDrawer open={drawerReady && view !== "conversation"} title="Thread work"
        onOpenChange={open => { if (!open) navigate("conversation"); }} initialFocus={closePage} finalFocus={openWork}>
        {workPage}
      </WorkDrawer>}
    </article>
  );
}

/** The browser's local storage, or nothing where the browser refuses it. */
const browserStorage = () => { try { return window.localStorage; } catch { return undefined; } };

/** What the empty artifacts list's Start delivery puts in the composer. */
const START_DELIVERY = "Start delivery for this idea.";

/** A sent message with what the person typed since, as one draft. */
const joinDrafts = (...texts: string[]) => texts.filter(text => text.trim()).join("\n\n");

function signalsOpeningSummary({ operationId, text }: { operationId?: string; text: string }) {
  if (!operationId?.startsWith("signals-thread:")) return null;

  const headlineEnd = text.indexOf("\n\n");
  if (headlineEnd <= 0) return null;

  const analysis = text.slice(headlineEnd + "\n\n".length);
  const sectionStart = analysis.search(/\n\n(?:Observations|Hypotheses)\n\n- /);
  if (sectionStart < 0) return null;
  return analysis.slice(0, sectionStart).trim() || null;
}

/** A message's delivery notice, under its bubble at the bubble's side. */
const UNDELIVERED = "message-undelivered mb-3 flex flex-wrap items-center justify-end gap-2 text-xs text-destructive";

/** Under a message that the page sends again by itself while Chief's workspace starts. */
const WAITING_FOR_CHIEF = "mb-3 text-right text-xs text-muted-foreground";

/** Under a message whose delivery is not settled: why, what the last Retry may have done, and Retry. */
function RetryRow({ sentence, uncertain, disabled, onRetry }: { sentence: string; uncertain?: string; disabled: boolean; onRetry: () => void }) {
  return (
    <p className={UNDELIVERED} role="status">
      {sentence}
      {uncertain && ` ${uncertain}`}
      <Button variant="outline" size="sm" disabled={disabled} onClick={onRetry}>Retry</Button>
    </p>
  );
}
