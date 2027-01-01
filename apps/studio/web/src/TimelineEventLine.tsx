import { useState } from "react";
import { Box, CircleCheck, Copy, FilePen, FileText, GitMerge, GitPullRequest, GitPullRequestClosed, MessageCircleQuestion, MessageSquare, MessagesSquare, PauseCircle, Share2, UserMinus, UserPlus } from "lucide-react";
import { MarkdownView } from "./MarkdownView";
import { SettingsText } from "./components/SettingsText";
import { TimelineRow } from "./components/TimelineRail";
import { TimelineFold } from "./TimelineFold";
import { EvidenceDisclosure } from "./components/EvidenceDisclosure";
import { useAgentConversation } from "./useAgentConversation";
import { paragraphs } from "./sandbox-summary.mjs";
import type { TimelineEvent } from "./thread-timeline.mjs";
import { TeamQuestionAnswer, type QuestionAnswering } from "./TeamQuestionAnswer";
import { ClampedText } from "./components/MessageAbout";
import { plainLines } from "./change-title.mjs";
import { cn } from "cn";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { StatusRegion } from "./components/StatusRegion";
import { Shimmer } from "./components/Shimmer";

const ICONS = {
  origin: MessagesSquare, person: UserPlus, sandbox: Box, result: CircleCheck, knowledge: FileText, question: MessageCircleQuestion, conversation: MessageSquare,
};
/** A conversation entry's own icon, by what happened. */
const ENTRY_ICONS: Record<string, typeof Box> = {
  participant_removed: UserMinus, revision: FilePen, review_requested: GitPullRequest, shared: Share2, decision: FileText,
  overlap: Copy, hold: PauseCircle, change: GitPullRequest,
};

/**
 * One line of the thread's timeline among its messages: what happened and a link or a
 * disclosure where there is more. Lines are quieter than messages, so the conversation stays first.
 * `working` shimmers a sandbox line while the work in that sandbox is still moving: its detail, else its title.
 */
export function TimelineEventLine({ event, onOpenArtifact, answering, working = false }: { event: TimelineEvent; onOpenArtifact: (id: string) => void; answering?: QuestionAnswering; working?: boolean }) {
  const entry = "entry" in event ? event.entry : undefined;
  const Icon = event.kind === "change" ? changeIcon(event.state) : (entry && ENTRY_ICONS[entry]) || ICONS[event.kind];
  // System activity reads muted; people's words, proposals and outcomes in full ink, at the same size.
  const system = "system" in event && event.system;
  const link = (label: string, artifactId?: string | null, href?: string | null) => artifactId
    ? <Button variant="link" size="inline" nativeButton={false} render={<span />} className={cn("timeline-event-link", LINK)} onClick={() => onOpenArtifact(artifactId)}>{label}</Button>
    : href ? <a className={LINK} href={href}>{label}</a> : <span>{label}</span>;
  if (event.kind === "conversation" && event.overlaps) {
    return <TimelineFold summary={event.text}>
      {event.overlaps.map((item, index) => <TimelineRow key={`${item.href ?? "private"}-${index}`} icon={<Icon aria-hidden="true" />}>
        <span className="wrap-anywhere" dir="auto">{link(item.title, null, item.href)}</span>
      </TimelineRow>)}
    </TimelineFold>;
  }
  return (
    <TimelineRow icon={<Icon aria-hidden="true" />} system={!!system}
      data-kind={event.kind} data-level={system ? "system" : "full"} data-quiet={"quiet" in event && event.quiet ? "true" : undefined}>
        <p className="timeline-event-line m-0 wrap-anywhere" title={event.at ? exactTime(event.at, event.kind === "change" ? event.since : null) : undefined}>
          <Shimmer active={working && !("detail" in event && event.detail)}><span dir="auto">{event.kind === "question" ? "The delivery sandbox asked a question" : event.kind === "sandbox" ? <SettingsText text={event.text} /> : event.text}</span></Shimmer>
          {event.kind === "change" && <> · {link(event.change, null, event.href)}</>}
          {event.kind === "change" && event.status && <> · <span>{event.status}</span></>}
          {event.kind === "knowledge" && <> · {link(event.change, event.artifactId, event.href)}</>}
          {event.kind === "conversation" && event.artifactId && <> · {link("View changes", event.artifactId)}</>}
          {event.kind === "conversation" && !event.artifactId && event.href && <> · {link("Open thread", null, event.href)}</>}
          {event.at && <EventTime at={event.at} since={event.kind === "change" ? event.since : null} />}
        </p>
        {/* A join merged into this, their first action on the thread. */}
        {"joined" in event && event.joined && !("join" in event && event.join) && <p className={DETAIL}>{event.joined}</p>}
        {/* The change's own description, one line until opened. */}
        {event.kind === "change" && event.description && <div className={cn("change-description whitespace-pre-line", DETAIL)}>
          <ClampedText lines={1}>{plainLines(event.description)}</ClampedText>
        </div>}
        {event.kind === "change" && event.results.length > 0 && <ChangeResults results={event.results} onOpenArtifact={onOpenArtifact} />}
        {(event.kind === "sandbox" || event.kind === "person") && event.detail && <p className={DETAIL} title={event.title}><Shimmer active={working}>{event.detail}</Shimmer></p>}
        {(event.kind === "knowledge" || event.kind === "conversation") && event.detail && <p className={DETAIL}>{event.detail}</p>}
        {/* A comment's, review note's or decision reason's own words. */}
        {event.kind === "conversation" && event.quote && <div className={QUOTE}><MarkdownView compact frontmatter={false} content={event.quote} /></div>}
        {event.kind === "question" && <QuestionAnswer event={event} answering={answering} />}
        {event.kind === "result" && <ResultDetail event={event} />}
        {/* Chief's opening line, when it says more than the thread's title. */}
        {event.kind === "origin" && event.opening && <div className={QUOTE}><MarkdownView compact content={event.opening} /></div>}
        {event.kind === "origin" && event.conversationId && <OriginConversation id={event.conversationId} />}
    </TimelineRow>
  );
}

/** A link inside a line: the line's own ink, underlined on a hairline until hovered. */
const LINK = "text-foreground underline decoration-border underline-offset-3 hover:decoration-current focus-visible:decoration-current";
const DETAIL = "m-0 text-xs text-muted-foreground wrap-anywhere";
/** A question, its answer, or someone's words: quoted text in primary ink, like the conversation. */
const QUOTE = "grid gap-2 border-l-2 border-border pl-3 text-foreground";
const LIST = "m-0 mt-2 grid list-none gap-1 p-0 [&_code]:text-xs";

const changeIcon = (state: string | null) => state === "merged" ? GitMerge : state === "rejected" || state === "closed" ? GitPullRequestClosed : GitPullRequest;

/** Group separators carry visible time; the event keeps its exact time for assistive readers and hover. */
function EventTime({ at, since }: { at: string; since: string | null }) {
  return <time className="sr-only" dateTime={at}>{` · ${exactTime(at, since)}`}</time>;
}

const exactTime = (at: string, since?: string | null) => since && since !== at
  ? `${new Date(since).toLocaleString()} – ${new Date(at).toLocaleString()}`
  : new Date(at).toLocaleString();

type ChangeEvent = Extract<TimelineEvent, { kind: "change" }>;

/** The result notes about a change, on its line: "1 result", opened to list them. */
function ChangeResults({ results, onOpenArtifact }: { results: ChangeEvent["results"]; onOpenArtifact: (id: string) => void }) {
  return <EvidenceDisclosure label={results.length === 1 ? "1 result" : `${results.length} results`}>
    <ul className={LIST} aria-label="Results">
      {results.map(result => <li key={result.key} title={exactTime(result.at)}>
        {result.artifactId
          ? <Button variant="link" size="inline" nativeButton={false} render={<span />} className={LINK} onClick={() => onOpenArtifact(result.artifactId!)}>{result.title}</Button>
          : result.href ? <a className={LINK} href={result.href}>{result.title}</a> : result.title}
        <EventTime at={result.at} since={null} />
      </li>)}
    </ul>
  </EvidenceDisclosure>;
}

type QuestionEvent = Extract<TimelineEvent, { kind: "question" }>;

/** The question in full, then its answer or who it waits for. */
function QuestionAnswer({ event, answering }: { event: QuestionEvent; answering?: QuestionAnswering }) {
  const mine = answering && event.questionId && event.respondentId === answering.currentUserId;
  return <div className={QUOTE}>
    <MarkdownView compact content={event.question} />
    {event.answer != null
      ? <MarkdownView compact content={`**${event.answeredBy} answered:** ${event.answer}`} />
      : mine ? <TeamQuestionAnswer questionId={event.questionId!} answering={answering} />
        : event.waitingFor && <p className={DETAIL}>Waiting for {event.waitingFor}</p>}
  </div>;
}

/** A delivery's own words, its checks and the repositories it changed, behind one disclosure. */
function ResultDetail({ event }: { event: Extract<TimelineEvent, { kind: "result" }> }) {
  if (!event.details && !event.checks.length && !event.repositories.length) return null;
  return <EvidenceDisclosure label="Details">
    {event.details && <MarkdownView compact content={paragraphs(event.details)} />}
    {event.checks.length > 0 && <ul className={LIST} aria-label="Checks">
      {event.checks.map(check => <li key={check.command}>{check.passed ? "Passed" : "Failed"} · <code>{check.command}</code></li>)}
    </ul>}
    {event.repositories.length > 0 && <ul className={LIST} aria-label="Repositories">
      {event.repositories.map(repository => <li key={`${repository.name}:${repository.branch}`}>
        {repository.name} · <code>{repository.branch}</code> · <code>{repository.commit}</code>
        {repository.pullRequest && <> · <a className={LINK} href={repository.pullRequest} target="_blank" rel="noreferrer">Pull request</a></>}
      </li>)}
    </ul>}
  </EvidenceDisclosure>;
}

/** A subtle inset surface shared by the Chief conversation transcript and its loading skeleton. */
const CONVERSATION_PANEL = "rounded-panel border border-border bg-surface-subtle px-3.5 py-3";

/** The conversation with Chief that opened the thread, read only when the reader opens it. */
function OriginConversation({ id }: { id: string }) {
  const [open, setOpen] = useState(false);
  return <EvidenceDisclosure label={open ? "Hide the conversation" : "Show the conversation"} onOpenChange={setOpen}>
    {open && <ConversationTranscript id={id} />}
  </EvidenceDisclosure>;
}

function ConversationTranscript({ id }: { id: string }) {
  const { messages, loaded, refusal } = useAgentConversation(id);
  if (refusal) {
    return <div className={CONVERSATION_PANEL}>
      <p role="alert" className="m-0 text-sm text-muted-foreground">{refusal}</p>
    </div>;
  }
  const shown = messages.filter(message => message.text.trim() && (message.role === "user" || message.role === "assistant"));
  if (!loaded && !shown.length) {
    return <div className={CONVERSATION_PANEL} data-slot="conversation-skeleton" aria-busy="true">
      <StatusRegion className="sr-only">Loading the conversation…</StatusRegion>
      <div aria-hidden="true" className="grid gap-3">
        <div className="grid gap-1.5">
          <Skeleton className="h-3 w-12 rounded-sm" />
          <Skeleton className="h-4 w-5/6" />
          <Skeleton className="h-4 w-2/5" />
        </div>
        <div className="grid gap-1.5">
          <Skeleton className="h-3 w-10 rounded-sm" />
          <Skeleton className="h-4 w-11/12" />
          <Skeleton className="h-4 w-3/5" />
        </div>
      </div>
    </div>;
  }
  if (!shown.length) {
    return <div className={CONVERSATION_PANEL}>
      <p className="m-0 text-sm text-muted-foreground">No messages in this conversation yet.</p>
    </div>;
  }
  return <div className={CONVERSATION_PANEL}>
    <ol className="m-0 grid list-none gap-3 p-0 text-foreground" aria-label="Conversation with Chief">
      {shown.map(message => <li key={message.id} className="grid gap-0.5">
        <span className="block text-xs font-medium text-muted-foreground uppercase">{message.role === "assistant" ? "Chief" : message.author || "You"}</span>
        <MarkdownView compact frontmatter={false} linkifySettings={message.role === "assistant"} content={message.text} />
      </li>)}
    </ol>
  </div>;
}
