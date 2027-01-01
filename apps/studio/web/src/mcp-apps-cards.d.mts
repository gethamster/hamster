import type { ChangeState } from "./change-labels.mjs";
import type { WalkthroughImage } from "./walkthrough-line.mjs";
import type { TeamWorkStatus } from "./thread-shapes";

export const INLINE_ROWS: number;
export const MORE_ROWS: number;

export type ToolResultLike = { structuredContent?: unknown; content?: unknown; isError?: boolean; _meta?: unknown };

export type ErrorCard = { kind: "error"; code: string; message: string; hint: string };
export type Person = { actor: string; at: string };
/** `proposedBy` is set only on proposals in a list that asked for them (open_decisions); search rows have none. */
export type DecisionRow = { id: string; title: string; typeLabel: string; standing: string; snippet: string; proposedBy: Person | null; studioUrl: string; waitingOnYou: boolean; project: string; projectName: string };
/** `canDecide`: this host can decide on a card and the member may accept or reject proposals. */
export type DecisionsCard = { kind: "decisions"; mode: "open" | "find"; query: string; decisions: DecisionRow[]; projectName: string; refreshPath: string; nextPath: string; waitingComplete: boolean; waitingTotal: number | null; total: number; canDecide: boolean; studioUrl: string };
/** `rel` and `direction` say which relation it is; `label` is its words, for display only. `standing` and `status` are
 * the linked document's, so a relation row can say whether it still holds. */
export type DecisionLink = { rel: string; direction: "outgoing" | "backlink"; label: string; id: string; title: string; standing: string; status: string; studioUrl: string };
export type DecisionReceipt = { id: string; action: string; actor: string; at: string; channel: string; note: string };
export type DecisionCard = {
  kind: "decision";
  project: string;
  document: { id: string; title: string; typeLabel: string; standing: string; rationale: string; appliesTo: string[]; body: string; linkWarning: string; status: string; studioUrl: string };
  links: DecisionLink[];
  receipts: DecisionReceipt[];
  proposedBy: Person | null;
  revision: string;
  canDecide: boolean;
};
export type CaptureRequest = { requestId: string; prompt: string; options: { id: string; label: string }[] };
export type CaptureCard = {
  kind: "capture";
  title: string;
  invocationId: string;
  createdAt: string;
  status: "pending" | "completed" | "failed" | "cancelled" | "input_required" | "working";
  resultText: string;
  errorMessage: string;
  errorTyped: boolean;
  requests: CaptureRequest[];
  activity: string;
  pollAfterMs: number;
  studioUrl: string;
  /** Documents the completed turn published; empty when it published none; null when the result does not say. */
  proposed: { documentId: string; studioUrl: string }[] | null;
};
export type MessageState = "pending" | "replied" | "acknowledged";
export type MessagePerson = { memberId: string; name: string };
export type MessageBody = { messageId: string; from: MessagePerson; recipients: (MessagePerson & { state: MessageState; respondedAt: string; accessGiven: boolean })[]; body: string; replyTo: string; sentAt: string };
/** `yourState` is empty when the viewer is the sender. */
export type MessageCard = MessageBody & { kind: "message"; yourState: MessageState | ""; replies: MessageBody[] };
export type ThreadQuestion = { id: string; question: string; answer: string };
export type ThreadDelivery = { id: string; sequence: number | null; state: string };
export type VerdictRow = {
  id: string; name: string; state: "fixing" | "failed" | "running" | "not_run" | "passed" | "needs_evidence";
  label: string; value: string; claim: string; evidenceUrl: string; requestUrl: string;
  source: { label: string; title: string; url: string } | null;
};
export type VerdictPanel = {
  state: string; label: string; summary: string; rows: VerdictRow[]; locked: boolean; mode: string;
  tone: "done" | "waiting" | "attention";
  reviewInStudio: boolean;
  evidence: string; retryUrl: string; reviseUrl: string; followUpUrl: string;
  settingsNote: string; settingsUrl: string;
};
export type VerdictCard = VerdictPanel & { contract: boolean; title: string; row: VerdictRow | null };
export type ThreadCard = {
  kind: "thread";
  threadId: string;
  title: string;
  state: string;
  stage: string;
  /** The thread's work state as Studio stores it: queued, running, waiting, ready, blocked, completed, failed or stopped. */
  work: string;
  waiting: string;
  actionRequired: boolean;
  openQuestions: ThreadQuestion[];
  deliveries: ThreadDelivery[];
  latestDelivery: ThreadDelivery | null;
  studioUrl: string;
  pullRequestUrl: string;
  /** Set only while the thread's preview opens. */
  previewUrl: string;
  change: SourceChange | null;
  changes: SourceChange[];
  verdict: VerdictCard | null;
  /** The card's one-time approvals for the change's step, from widget-only `_meta`; "" when none was given. */
  approvals: { submit: string; approve: string };
  /** The thread's media from widget-only `_meta`: images as inline data, videos as member links on Studio's origin. */
  media: ThreadMedia;
  /** How many images and videos the thread holds (its read's `media`), of which the card shows `media`. */
  mediaCount: { images: number; videos: number };
  /** The origin of `studioUrl`, or "" without one. */
  studioOrigin: string;
  /** The `show_thread` read itself, which the full page tells its timeline from (`cardTimeline`). */
  read: TeamWorkStatus;
};
/** One shown item: an image (`src`, inline data) or a video (`video`, its member link, with `src` its poster or ""). */
export type MediaImage = WalkthroughImage & { id: string; preview: string; video: string; changes: { changeId: string; headSha: string }[] };
export type ThreadMedia = { rows: MediaImage[][]; images: MediaImage[] };
export type SourceChange = {
  id: string;
  verdict: VerdictPanel | null;
  /** our_git (submitted for review, then approved) or github (an open pull request, approved and merged here). */
  provider: string;
  state: ChangeState;
  label: string;
  /** The change's own title, the thread's words; "" when it has none. */
  title: string;
  canReview: boolean;
  canApprove: boolean;
  /** The person's own Git access on the project: write submits for review, merge approves. */
  access: { review: boolean; approve: boolean };
  repository: string;
  branch: string;
  baseBranch: string;
  headSha: string;
  /** The exact base reviewed against; approving a pull request sends it back. */
  baseSha: string;
  mergeSha: string;
  blockers: string[];
  files: { path: string; additions: number; deletions: number }[];
  fileCount: number;
  additions: number;
  deletions: number;
  project: string;
  studioUrl: string;
};
export type ThreadActionKey = "submit" | "approve" | "pullRequest" | "preview" | "change" | "studio";
export type ThreadAction = { key: ThreadActionKey; label: string; primary: boolean };
export type ThreadRow = { id: string; title: string; state: string; stage: string; studioUrl: string };
export type ThreadsCard = { kind: "threads"; threads: ThreadRow[]; total: number; studioUrl: string };
export type GuidanceEntry = { id: string; title: string; why: string; studioUrl: string };
export type GuidanceCard = {
  kind: "guidance";
  decisions: GuidanceEntry[];
  method: GuidanceEntry[];
  openProposals: GuidanceEntry[];
  openQuestions: { id: string; question: string }[];
  gaps: string[];
  complete: boolean;
  studioUrl: string;
};
export type SourceRepository = { fullName: string; baseBranch: string; private: boolean };
export type SourceCard = {
  kind: "source";
  provider: string;
  connected: boolean;
  ready: boolean;
  statusLabel: string;
  summary: string;
  repositories: SourceRepository[];
  actionLabel: string;
  studioUrl: string;
  connect?: ConnectRow;
};
/** The source card's connect row for the service `show_source` was asked about; a connected row has no Connect. */
export type ConnectRow = { service: string; connected: boolean; title: string; description: string };
export function connectRow(source: Record<string, unknown>): ConnectRow | null;
export function connectCall(service: string): { path: string; body?: string };
/** A started sign-in: the link Connect opens and what the person does next (`next`), or why it couldn't start. */
export type ConnectOutcome = ActionOutcome & { url: string; next: string; attemptId?: string; codeEntry?: boolean };
export function connectOutcome(result: ToolResultLike): ConnectOutcome;
export function connectContext(row: ConnectRow, outcome: ConnectOutcome): string;
/** `title` is set only for a card whose tool starts a Chief ask (capture), whose outcome a cancelled call can't tell. */
export type CancelledCard = { kind: "cancelled"; message: string; studioUrl: string; title?: string };
export type QuestionOption = { id: string; label: string };
export type QuestionCard = {
  kind: "question";
  threadId: string;
  threadTitle: string;
  threadState: string;
  projectName: string;
  questionId: string;
  question: string;
  answer: string;
  options: QuestionOption[];
  openCount: number;
  studioUrl: string;
};
export type IncidentCard = {
  kind: "incident";
  incidentId: string;
  title: string;
  severity: string;
  severityLabel: string;
  status: string;
  statusLabel: string;
  summary: string;
  impact: string;
  service: string;
  environment: string;
  openedAt: string;
  threadId: string;
  threadUrl: string;
  workState: string;
  studioUrl: string;
};
export type Card = { kind: "loading" } | ErrorCard | CancelledCard | DecisionsCard | DecisionCard | CaptureCard | MessageCard | ThreadCard | ThreadsCard | GuidanceCard | SourceCard | QuestionCard | IncidentCard;

export function cardMeta(result: ToolResultLike | null | undefined): { kind: string; title: string };
export function cardProject(result: ToolResultLike | null | undefined): string;
export function inProject(name: string, args: Record<string, unknown>, project: string): Record<string, unknown>;
export function refusal(result: ToolResultLike, kind: string): ErrorCard;
export function documentUrl(studioUrl: string | undefined, id: string | null): string;
export function decisionsCard(data: unknown): DecisionsCard;
export function decisionPage(result: ToolResultLike): Card;
export function typeLabel(type: unknown): string;
export function decisionCard(data: unknown): DecisionCard;
export function messageCard(data: unknown): MessageCard;
export function ackPath(card: MessageCard): string;
export function messageReplyPath(card: MessageCard, operationId: string): string;
export function ackOutcome(result: ToolResultLike): ActionOutcome;
export function questionCard(data: unknown): QuestionCard;
export function questionAnswerPath(card: QuestionCard, operationId: string): string;
export function questionAnswerOutcome(result: ToolResultLike): ActionOutcome;
export function incidentCard(data: unknown): IncidentCard;
export function captureActivity(progress: unknown): string;
export function captureCard(data: unknown, input?: unknown): CaptureCard;
export function captureStudioUrl(card: CaptureCard): string;
export function distinctStage(state: string, stage: string): string;
export function threadCard(data: unknown, meta?: unknown): ThreadCard;
export function mediaFromMeta(meta: unknown, studioOrigin?: string): ThreadMedia;
export function mediaRows(items: { side?: "Before" | "After"; pair?: string; image: MediaImage }[]): MediaImage[][];
export function memberVideoUrl(value: unknown, studioOrigin: string): string;
export type PictureLoad = { id: string; url: string; preview: number; inline: number };
export function pictureSource(image: MediaImage, loaded: PictureLoad | null): { src: string } | { srcSet: string };
export function previewToLoad(image: MediaImage, loaded: PictureLoad | null): string;
export function sourceChange(value: unknown, studioOrigin: string): SourceChange | null;
export type ChangeRow = { id: string; title: string; subtitle: string; label: string; studioUrl: string };
export function changeRows(changes: SourceChange[]): ChangeRow[];
export const THREAD_WORDS: {
  verdict: {
    title: string; contract: string; locked: string; open: string; evidence: string; revise: string; request: string;
    retry: string; openFollowUp: string; openVariables: string;
  };
  delivered: string; media: (images: number, videos: number) => string; files: (count: number, additions: number, deletions: number) => string;
  mergingInto: (base: string) => string; mergedInto: (base: string) => string;
  submit: string; submitting: string; submitted: string; approve: string; approving: string; approved: string;
  openPreview: string; openPullRequest: string; openInStudio: string; reviewInStudio: string; openChangeInStudio: string; reviewChangeInStudio: string;
  needsWrite: (project: string) => string; needsMerge: (project: string, canReview: boolean) => string; needsPullRequestMerge: string; held: string;
  showMedia: string; changes: string; earlier: string;
  askHelp: string;
  closed: { blocked: string; failed: string; merged: string; stopped: string }; answerFirst: string; chatCantRun: string; refused: string;
};
export const DELIVERY_LABELS: Record<string, string>;
export function changeStep(change: SourceChange | null): { act: "" | "submit" | "approve"; note: string };
export function changeAct(card: ThreadCard): "" | "submit" | "approve";
export function threadActionPlan(card: ThreadCard): ThreadAction[];
export function threadMeta(card: ThreadCard): string;
export function proseParts(value: unknown, studioUrl: unknown): { text: string; href?: string }[];
export function hostLink(href: unknown, origin: string): string | null;
export function changesMerged(card: ThreadCard): boolean;
export function changesSaidMerged(card: ThreadCard): boolean;
export function threadNote(card: ThreadCard): string;
export function threadsCard(data: unknown): ThreadsCard;
export function whyText(item: unknown): string;
export function inlineText(value: unknown): string;
export function guidanceCard(data: unknown): GuidanceCard;
export function sourceCard(data: unknown): SourceCard;
export function cardKind(result: ToolResultLike | null | undefined, tool: string): string;
export function isChatGPTHost(openai: unknown): boolean;
export function expandsInPlace(hostContext: unknown): boolean;
export function isFullLayout(hostContext: unknown, entrypoint: boolean, chatgpt: boolean): boolean;
export function hostShowsTitle(hostContext: unknown, entrypoint: boolean, chatgpt: boolean): boolean;
export function isEntrypoint(tool: string, input: unknown, result: ToolResultLike | null | undefined): boolean;
export function cardModel(kind: string, result: ToolResultLike | null | undefined, input?: unknown): Card;
export function pollStep(result: ToolResultLike): "open" | "settled" | "retry" | "refused";
export function answerPath(card: CaptureCard, requestId: string, optionId: string): string;
/** `studioUrl` links the Studio page to act on instead; `calm` marks a notice that isn't an error. */
export type ActionOutcome = { done: boolean; message: string; retry: boolean; refresh: boolean; studioUrl?: string; calm?: boolean; host?: boolean };
export function answerOutcome(result: ToolResultLike): ActionOutcome;
export function hostRefused(): ToolResultLike;
export function toolCancelled(studioUrl?: string): ToolResultLike;
export function decisionLabel(document: { status: string; standing: string }): string;
/** A list row's meta line: its text, what a screen reader says for it, and the person it names (for their avatar). */
export function rowMeta(row: DecisionRow, canDecide: boolean, locale?: string, now?: Date): { text: string; name: string; person: Person | null };
/** `verb` is the fact label and the screen reader's lead ("Proposed"); `channel` names a decision made on a card. */
export type PersonChip = { verb: string; actor: string; date: string; channel: string };
type ByAction<T> = Record<"accept" | "reject", T>;
export const CARD_WORDS: {
  messageFrom: (name: string) => string; messageReplyFrom: (name: string) => string; messageSent: string;
  messageStates: Record<"pending" | "replied" | "acknowledged", string>; recipientStates: Record<"pending" | "replied" | "acknowledged", string>; accessGiven: string;
  gotIt: string; gettingIt: string; reply: string; replying: string; replyPlaceholder: string; sendReply: string; replyInChat: string; replies: string; recipients: string; notRecorded: string;
  questionWaiting: string; questionAnswered: string; answerPlaceholder: string; sendAnswer: string; sendingAnswer: string; answerRecorded: string;
  openIncident: string; openThread: string; impact: string;
  incidentStatusLabels: Record<string, string>; severityLabels: Record<string, string>;
  connect: (name: string) => string; connectAction: string; connecting: string; connected: string; signInNotStarted: string;
  githubLine: string; githubAccountLine: string; subscriptionLine: (name: string) => string;
  pasteCode: string; enterCode: (code: string) => string;
  standsBehind: Record<"proposed" | "accept" | "reject" | "retire", string>;
  personName: (verb: string, actor: string, date: string) => string;
  note: string;
  more: (count: number) => string;
  moreName: (count: number) => string;
  awaitingYourDecision: string;
  awaitingYourDecisionBy: (actor: string) => string;
  appliesTo: string;
  allDecisions: string;
  waitingOnYou: string;
  nothingWaiting: string;
  waitingIncomplete: string;
  openAll: (total: number) => string;
  why: string;
  relations: string;
  activity: string;
  loading: string;
  deciding: ByAction<string>;
  decided: ByAction<string>;
  refused: string;
  unreachable: string;
  unreachableOrStudio: string;
  chatCantRun: string;
  nothingDecided: string;
  changed: string;
};
export function personChip(card: DecisionCard, locale?: string, now?: Date): PersonChip | null;
export function replacedBy(card: DecisionCard): DecisionLink | null;
export function meaningLink(card: DecisionCard): DecisionLink | null;
export function decisionNote(card: DecisionCard): string;
export function inlineChips(card: DecisionCard, locale?: string, now?: Date): { person: PersonChip | null; link: DecisionLink | null; more: number };
export function relationGroups(links: DecisionLink[]): { key: string; label: string; links: DecisionLink[] }[];
export type DecisionFact =
  | { kind: "person"; label: string; person: PersonChip }
  | { kind: "link"; label: string; link: DecisionLink }
  | { kind: "tags"; label: string; tags: string[] };
export function decisionFacts(card: DecisionCard, locale?: string, now?: Date): DecisionFact[];
export function decideOutcome(result: ToolResultLike, studioUrl?: string, words?: { chatCantRun: string; refused: string }): ActionOutcome;
export function rereadOutcome(outcome: ActionOutcome, card: Card): ActionOutcome;
export function settleChangeOutcome(outcome: ActionOutcome, read: ThreadCard | null, action: "submit" | "approve"): ActionOutcome;
export type DecideOperation = { action: "accept" | "reject"; id: string };
export function operationFor<A extends string = DecideOperation["action"]>(pending: { action: A; id: string } | null, action: A, mint: () => string): { action: A; id: string };
export function pendingOperation(operation: DecideOperation, outcome: ActionOutcome): DecideOperation | null;
export const REREAD_ON_VIEW_MS: number;
export function rereadOnView(state: { wasOut: boolean; settling: boolean; last: number; now: number }): boolean;
export function rereadApplies(state: { started: number; decides: number; settling: boolean }): boolean;
export function refreshedRow(row: DecisionRow, card: Card | undefined): DecisionRow;
export function followUpResult(previous: ToolResultLike | null | undefined, next: ToolResultLike): ToolResultLike;
export function withStructuredContent<T extends ToolResultLike>(result: T): T;

export const POLL_FLOOR_MS: number;
export const POLL_CEILING_MS: number;
export const POLL_LIMIT_MS: number;
export function nextPollDelay(previous: number | null | undefined, pollAfterMs?: number): number;
export function keepPolling(elapsedMs: number): boolean;
export function fence(value: unknown): string;
export const CAPTURE_WORDS: { savedTitle: string; saved: string; savedThenFailed: string; savedNothing: string; savedNothingSilent: string };
export function captureContext(card: CaptureCard): string;
export function cancelledCaptureContext(card: CancelledCard): string;
export function captureStoppedContext(card: CaptureCard, refusalCode?: string): string;
export function decisionContext(document: DecisionCard["document"]): string;
export function elapsed(since: string, now?: number): string;
export function isStudioUrl(url: string, origin: string): boolean;
