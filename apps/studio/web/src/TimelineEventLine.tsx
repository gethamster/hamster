import { useState } from "react";
import { Box, CircleCheck, FilePen, FileText, GitMerge, GitPullRequest, GitPullRequestClosed, MessageCircleQuestion, MessageSquare, MessagesSquare, UserMinus, UserPlus } from "lucide-react";
import { MarkdownView } from "./MarkdownView";
import { EvidenceDisclosure } from "./components/EvidenceDisclosure";
import { useAgentConversation } from "./useAgentConversation";
import { paragraphs } from "./sandbox-summary.mjs";
import { eventTime, timeSpan, type TimelineEvent } from "./thread-timeline.mjs";
import { TeamQuestionAnswer, type QuestionAnswering } from "./TeamQuestionAnswer";
import "./timeline-event.css";

const ICONS = {
  origin: MessagesSquare, person: UserPlus, sandbox: Box, result: CircleCheck, knowledge: FileText, question: MessageCircleQuestion, conversation: MessageSquare,
};
/** A conversation entry's own icon, by what happened. */
const ENTRY_ICONS: Record<string, typeof Box> = {
  participant_removed: UserMinus, revision: FilePen, review_requested: GitPullRequest, decision: FileText,
};

/**
 * One line of the thread's timeline among its messages: what happened, when, and a link or a
 * disclosure where there is more. Lines are quieter than messages, so the conversation stays first.
 */
export function TimelineEventLine({ event, onOpenArtifact, answering }: { event: TimelineEvent; onOpenArtifact: (id: string) => void; answering?: QuestionAnswering }) {
  const entry = "entry" in event ? event.entry : undefined;
  const Icon = event.kind === "change" ? changeIcon(event.state) : (entry && ENTRY_ICONS[entry]) || ICONS[event.kind];
  // System activity reads as a small muted line; people's words, proposals and outcomes full size.
  const system = "system" in event && event.system;
  return (
    <div className="timeline-event" data-kind={event.kind} data-level={system ? "system" : "full"} data-quiet={"quiet" in event && event.quiet ? "true" : undefined}>
      <Icon size={system ? 14 : 16} aria-hidden="true" className="timeline-event-icon" />
      <div className="timeline-event-body">
        <p className="timeline-event-line">
          <span dir="auto">{event.kind === "question" ? "The delivery sandbox asked a question" : event.text}</span>
          {event.kind === "change" && <> · {event.href ? <a href={event.href}>{event.change}</a> : <span>{event.change}</span>}</>}
          {event.kind === "change" && event.status && <> · <span className="timeline-event-status">{event.status}</span></>}
          {event.kind === "knowledge" && <> · {event.artifactId
            ? <button type="button" className="timeline-event-link" onClick={() => onOpenArtifact(event.artifactId!)}>{event.change}</button>
            : event.href ? <a href={event.href}>{event.change}</a> : <span>{event.change}</span>}</>}
          {event.at && <EventTime at={event.at} since={event.kind === "change" ? event.since : null} />}
        </p>
        {/* A join merged into this, their first action on the thread. */}
        {"joined" in event && event.joined && !("join" in event && event.join) && <p className="timeline-event-detail">{event.joined}</p>}
        {event.kind === "change" && event.results.length > 0 && <ChangeResults results={event.results} onOpenArtifact={onOpenArtifact} />}
        {(event.kind === "sandbox" || event.kind === "person") && event.detail && <p className="timeline-event-detail" title={event.title}>{event.detail}</p>}
        {(event.kind === "knowledge" || event.kind === "conversation") && event.detail && <p className="timeline-event-detail">{event.detail}</p>}
        {/* A comment's, review note's or decision reason's own words. */}
        {event.kind === "conversation" && event.quote && <div className="timeline-event-quote"><MarkdownView compact frontmatter={false} content={event.quote} /></div>}
        {event.kind === "question" && <QuestionAnswer event={event} answering={answering} />}
        {event.kind === "result" && <ResultDetail event={event} />}
        {/* Chief's opening line, when it says more than the thread's title. */}
        {event.kind === "origin" && event.opening && <div className="timeline-event-quote"><MarkdownView compact content={event.opening} /></div>}
        {event.kind === "origin" && event.conversationId && <OriginConversation id={event.conversationId} />}
      </div>
    </div>
  );
}

const changeIcon = (state: string | null) => state === "merged" ? GitMerge : state === "rejected" ? GitPullRequestClosed : GitPullRequest;

/** When it happened: a change spans from when it was raised to its latest event ("7:09 → 7:12 AM"). */
function EventTime({ at, since }: { at: string; since: string | null }) {
  return <time className="timeline-event-time" dateTime={at}>{since ? timeSpan(since, at) : eventTime(at)}</time>;
}

type ChangeEvent = Extract<TimelineEvent, { kind: "change" }>;

/** The result notes about a change, on its line: "1 result", opened to list them. */
function ChangeResults({ results, onOpenArtifact }: { results: ChangeEvent["results"]; onOpenArtifact: (id: string) => void }) {
  return <EvidenceDisclosure label={results.length === 1 ? "1 result" : `${results.length} results`}>
    <ul className="timeline-event-list" aria-label="Results">
      {results.map(result => <li key={result.key}>
        {result.artifactId
          ? <button type="button" className="timeline-event-link" onClick={() => onOpenArtifact(result.artifactId!)}>{result.title}</button>
          : result.href ? <a href={result.href}>{result.title}</a> : result.title}
        {" "}<time className="timeline-event-time" dateTime={result.at}>{eventTime(result.at)}</time>
      </li>)}
    </ul>
  </EvidenceDisclosure>;
}

type QuestionEvent = Extract<TimelineEvent, { kind: "question" }>;

/** The question in full, then its answer or who it waits for. */
function QuestionAnswer({ event, answering }: { event: QuestionEvent; answering?: QuestionAnswering }) {
  const mine = answering && event.questionId && event.respondentId === answering.currentUserId;
  return <div className="timeline-event-quote">
    <MarkdownView compact content={event.question} />
    {event.answer != null
      ? <MarkdownView compact content={`**${event.answeredBy} answered:** ${event.answer}`} />
      : mine ? <TeamQuestionAnswer questionId={event.questionId!} answering={answering} />
        : event.waitingFor && <p className="timeline-event-detail">Waiting for {event.waitingFor}</p>}
  </div>;
}

/** A delivery's own words, its checks and the repositories it changed, behind one disclosure. */
function ResultDetail({ event }: { event: Extract<TimelineEvent, { kind: "result" }> }) {
  if (!event.details && !event.checks.length && !event.repositories.length) return null;
  return <EvidenceDisclosure label="Details">
    {event.details && <MarkdownView compact content={paragraphs(event.details)} />}
    {event.checks.length > 0 && <ul className="timeline-event-list" aria-label="Checks">
      {event.checks.map(check => <li key={check.command}>{check.passed ? "Passed" : "Failed"} · <code>{check.command}</code></li>)}
    </ul>}
    {event.repositories.length > 0 && <ul className="timeline-event-list" aria-label="Repositories">
      {event.repositories.map(repository => <li key={`${repository.name}:${repository.branch}`}>
        {repository.name} · <code>{repository.branch}</code> · <code>{repository.commit}</code>
        {repository.pullRequest && <> · <a href={repository.pullRequest} target="_blank" rel="noreferrer">Pull request</a></>}
      </li>)}
    </ul>}
  </EvidenceDisclosure>;
}

/** The conversation with Chief that opened the thread, read only when the reader opens it. */
function OriginConversation({ id }: { id: string }) {
  const [open, setOpen] = useState(false);
  return <details className="evidence-disclosure" onToggle={event => setOpen(event.currentTarget.open)}>
    <summary><span className="evidence-disclosure-label">Show the conversation</span></summary>
    <div>{open && <ConversationTranscript id={id} />}</div>
  </details>;
}

function ConversationTranscript({ id }: { id: string }) {
  const { messages, refusal } = useAgentConversation(id);
  if (refusal) return <p>{refusal}</p>;
  const shown = messages.filter(message => message.text.trim() && (message.role === "user" || message.role === "assistant"));
  if (!shown.length) return <p>Loading the conversation…</p>;
  return <ol className="timeline-event-transcript" aria-label="Conversation with Chief">
    {shown.map(message => <li key={message.id}>
      <span className="timeline-event-author">{message.role === "assistant" ? "Chief" : message.author || "You"}</span>
      <MarkdownView compact frontmatter={false} content={message.text} />
    </li>)}
  </ol>;
}
