// The two shapes the server gives a thread. The thread list (`GET /api/v1/threads`,
// `workspace/list.rs`) gives a summary of each thread, read from stored state; a thread's own
// read and every command or create response (`workspace/projection.rs::project_thread`) give its
// detail, which adds a live refresh of the thread's execution. List rows read summaries only, so
// a row looks the same whether or not its thread is open.
import type { MessageAttachment } from "./components/MessageAttachments";
import type { ThreadActivity } from "./thread-activity.mjs";
import type { UndeliveredMessage } from "./api";
import type { StartImage } from "./start-image.mjs";
import type { ThreadPreview } from "./preview-line.mjs";
import type { ThreadHold } from "./thread-timeline.mjs";
import type { ThreadScreenshot } from "./walkthrough-line.mjs";
import type { ThreadMedia } from "./media-card.mjs";

export type ThreadPhase = "discovery" | "building" | "prototype" | "review" | "released";
/** The attention state a status maps to, as the filter tabs read it. */
/** "Open": nothing is under way and nothing waits for anyone (a quiet record thread). */
export type AttentionState = "Needs you" | "Working" | "Open" | "Done";

/** A thread message as people read it (`projection.rs::message`), with its forwarding address. */
export interface ThreadMessage {
  id: string;
  authorId: string;
  author: string;
  text: string;
  at: string;
  /** The operation ID of the command that stored it: how a sender knows its own message. */
  operationId?: string;
  sourceId?: string;
  destinationId?: string;
  deliveryId?: string;
  attachments?: MessageAttachment[];
  /** The images and videos sent with it (`media/composer.rs`); they show under it, from the thread's `media`. */
  mediaIds?: string[];
  /** Stored in the thread, but Chief did not receive it: the command to resend. */
  undelivered?: UndeliveredMessage;
}

/** What a thread's team work waits for (`team_work/attention.rs`), with the stage and state a
 * person sees for the thread. */
export interface TeamWorkAttention {
  stage: string;
  state: AttentionState;
  /** How the work stands, for labels: done, done_no_change, stopped, in_progress, open or needs_you. Absent from an older server. */
  key?: string;
  /** Every waiting reason carries its message and whether a person must act (`attention.rs`). */
  waitingFor: { kind: string; message: string; actionRequired: boolean; actorId?: string | null; exhausted?: boolean; [field: string]: unknown } | null;
  /** What the list shows (`team_work/status.rs`). Absent from an older server. */
  status?: ThreadStatus;
}

/** A thread's status as the list shows it: one of needs_you, waiting, idle, not_started, in_progress, failed, done, closed. */
export interface ThreadStatus {
  key: string;
  label: string;
  /** The reason line; a warning for finished work whose commits were not sent for review. */
  detail: string | null;
  waitingOn: { id: string; name?: string | null; members?: { id: string; name?: string | null }[] } | null;
  /** What the list offers: nudge the person it waits on, or send the thread's commits for review. */
  action: { kind: "nudge"; recipientId: string; recipientName?: string | null } | { kind: "send_for_review"; repositoryId: string; head: string } | null;
  /** Closed: why, by whom and when (`team_work/status.rs`). Absent from an older server. */
  closed?: { reason: "finished" | "replaced" | "dropped"; note?: string | null; by?: string | null; byName?: string | null; at?: string | null; replacedBy?: { id: string; title: string } | null } | null;
}

/** A review of an artifact's current version. */
export interface ArtifactReview {
  id: string;
  reviewerId: string;
  requestedBy: string;
  checkpointId: string;
  version: number;
  status: "pending" | "approved" | "rejected" | "cancelled";
  comment: string;
  at: string;
  decidedAt: string | null;
}

/** An artifact as the list gives it: enough for its row and its review status. */
export interface ArtifactSummary {
  id: string;
  documentId: string;
  threadId: string;
  kind: string;
  title: string | null;
  path: string | null;
  status: "draft" | "pending" | "approved";
  reviews: ArtifactReview[];
  pinned: boolean;
  revision: number;
  version: number;
}

/** A stored prototype version the viewer can see (one of `data.backendVersions`). */
export interface PrototypeSummary {
  /** The preview's id. */
  id: string;
  threadId: string;
  /** The version's number. */
  revision: number;
  versionId: string;
  brief: string | null;
}

export interface DiscussionSummary {
  id: string;
  ownerId: string;
  parentId: string | null;
  title: string;
  handoff: string;
  pinned: boolean;
  /** The latest message the viewer can read, if any. */
  lastMessage: ThreadMessage | null;
}

/** The fields a summary and a detail both carry, with the same meaning. */
interface ThreadFields {
  id: string;
  orgId: string;
  projectId: string | null;
  project: string;
  version: number;
  runId: string | null;
  title: string;
  summary: string;
  brief: string;
  phase: ThreadPhase;
  revision: number;
  stage: string;
  state: AttentionState;
  pinned: boolean;
  viewerId: string;
}

/** A thread as the list gives it. `stage` and `state` come from its stored execution status, its
 * open execution questions for the viewer and its team work. */
export interface ThreadSummary extends ThreadFields {
  teamWork: { attention: TeamWorkAttention; activity?: ThreadActivity };
  /** Who started the thread (a person or an agent), and when it last changed. */
  creatorId?: string | null;
  creator?: string | null;
  updatedAt?: string;
  /** The latest thread message the viewer can read, if any. */
  lastMessage: ThreadMessage | null;
  /** Whether this member may Close or Reopen the thread. Absent from an older server. */
  closure?: { canClose: boolean };
  discussions: DiscussionSummary[];
  records: { artifacts: ArtifactSummary[]; prototypes: PrototypeSummary[] };
}

/** An artifact as a thread's detail gives it: its document, content, reviews and conversation. */
export interface ArtifactDetail extends ArtifactSummary {
  knowledgeRevision: string;
  sequence: number;
  body: string;
  content: string;
  permissions: Record<string, boolean>;
  at: string;
  messages: ThreadMessage[];
  producer: string;
  versions: { id: string; checkpointId: string; revision: string; version: number; title: string | null; body?: string | null; at: string }[];
  reviewEvents: { id: string; reviewerId: string | null; version: number; status: string; comment: string; at: string }[];
  conversationId: string | null;
  /** The knowledge file it shows. */
  fileId?: string;
  /** Who put it on the thread, when a member did (`knowledge_files/thread.rs`). */
  attachedBy?: string | null;
  /** Its latest acceptance, when accepted. */
  acceptedAt?: string | null;
  acceptedBy?: string | null;
}

export interface PrototypeDetail extends PrototypeSummary {
  title: string;
  url: string | null;
  commit: string;
  artifactDigest: string | null;
  changes: unknown[] | null;
  artifactIds: string[];
  artifactVersions: unknown[] | null;
  at: string;
}

/** An approval or release record of a prototype version, read live from Releases. */
export interface DeliveryRecord {
  id: string;
  threadId: string;
  title: string;
  revision: number;
  prototypeId: string;
  artifactIds: string[];
  artifactVersions: unknown[] | null;
  at: string;
  [field: string]: unknown;
}

export interface DiscussionDetail extends Omit<DiscussionSummary, "lastMessage"> {
  object: null;
  recordIds: string[];
  messages: ThreadMessage[];
  conversationId: string | null;
}

export type ReleaseStatus = "awaiting-approval" | "held" | "ready" | "deploying" | "verified" | "recovery-required";

/** A thread's execution lifecycle, refreshed from Horde and Releases when the thread is read. */
export interface ThreadLifecycle {
  currentVersionId: string;
  versions: Record<string, unknown>[];
  questions: { id: string; versionId: string | null; text: string; assigneeId: string | null; answer: string | null; status: string; evidence: string; at: string }[];
  reviews: { id: string; versionId: string; actorId: string; decision: string; comment: string; at: string }[];
  findings: Record<string, unknown>[];
  release: { versionId: string; policy: string; status: ReleaseStatus; requiredReviewerIds: string[]; evidence?: string };
  events: unknown[];
}

/** A thread's team-work status (`team_work.rs::status_with`), as a thread's detail gives it. */
export interface TeamWorkStatus {
  /** Latest model call actually claimed by the built-in coding session; never Chief or a current default. */
  codingModel?: string | null;
  codingAttempts?: { harness: string; state: string; updatedAt: string }[];
  attention: TeamWorkAttention;
  activity?: ThreadActivity;
  state: string | null;
  progress: string | null;
  /** Each change's state and branch (`team_work.rs` `show_changes`): a sandbox's own change is on
   * `threads/<threadId>`; a change raised from a person's branch names it, and who raised it. */
  sourceChanges?: {
    id: string; repository: string; state: string; checksWait?: import('./change-labels.mjs').ChecksWait; provider?: string; title?: string; description?: string | null;
    branch?: string; sourceBranch?: string | null; headSha?: string; mergeSha?: string | null;
    requestedBy?: string; raisedBy?: string | null;
    approvedBy?: string; approvedAt?: string;
    /** The change's own summary: its first commit's subject (`our_git::kept_stats`), once Studio has read it. */
    subject?: string | null;
    /** When it was raised, last moved and rejected (`team_work.rs` `attribute`), for the timeline. */
    raisedAt?: string; updatedAt?: string; rejectedAt?: string; rejectedBy?: string;
  }[];
  /** When the work last changed state or progress (`team_work.updated_at`). */
  updatedAt?: string | null;
  /** The thread's own pull request address (`team_work.rs` `show_changes`), else the one its summary links. */
  pullRequest?: string | null;
  /** The thread's Delivery results, oldest first (`team_work/completion.rs` `results`): each
   * cites its validation runs and, from level 8 of studio-agent-api, what the status card shows. */
  results?: {
    fileId?: string;
    /** When the delivery reported it. */
    at?: string;
    validationRuns?: { command: string[]; exitCode: number | null }[];
    delivered?: {
      title: string | null;
      details?: string | null;
      repositories: { name: string; branch: string; commit: string; pullRequest: string | null }[];
    };
  }[];
  /** What the thread's hosted model calls and sandbox time add to the bill (`team_work/spend.rs`); absent with neither. */
  spend?: { billedUsd: number; modelUsd: number; sandboxUsd: number; sandboxCharging?: boolean; sandboxPricesCurrent?: boolean; tokens: number; sandboxSeconds: number };

  /** The newest sandbox's size and whether it can run Docker (`team_work.rs` `sandbox_shape`); null before an owner reported them. */
  sandbox?: { size: string | null; docker: boolean | null; words: string | null } | null;
  /** `observedAt`: when the runtime reported this phase; absent on an observation older than it. */
  workspace: { phase: string; generation: number; draftCheckpoint?: string | null; hydratedRevision?: string | null; previewHeld?: boolean; observedAt?: string } | null;
  deliveries: { id: string; sequence: number; state: string; attempts: number; failureCode: string | null }[];
  questions: { id: string; question: string; respondentId: string; answer: string | null; answeredBy: string | null; answeredAt: string | null }[];
  /** The thread's latest environment recovery (`team_work/recovery.rs::latest`). */
  recovery: {
    generation: number;
    lostGeneration: number;
    lostSandboxId: string | null;
    sandboxId: string;
    restarted: boolean;
    /** The replaced generation ended in a planned move to Docker, not a loss. */
    moved: boolean;
    /** The Docker command that asked for the move, redacted, when the sandbox recorded one. */
    trigger?: string | null;
    lostReason: string | null;
    lostAt: string;
    recoveredAt: string;
    replaces: number[];
    filesLost: boolean;
    /** The new sandbox holds a copy of the files (a step up in size or a move to Docker). */
    filesCopied: boolean;
    /** Nobody knows whether the files came along; the agent looks first. */
    filesUnknown: boolean;
    checkpointId: string | null;
    checkpointSavedAt: string | null;
    restoreLostAt: string | null;
    captureWindowSeconds: number | null;
    captureBoundSeconds: number;
    withinBound: boolean;
    reconciledAt: string | null;
  } | null;
  scopeBinding: { revision: string; scope: { title: string; path: string }; decisions: { title: string; path: string }[]; method: { title: string; path: string }[] } | null;
  startImages: StartImage[];
  previews: ThreadPreview[];
  screenshots: ThreadScreenshot[];
  [field: string]: unknown;
}

/** An accepted knowledge file at the project's head: `knowledge_files/graph.rs::summary` plus the
 * `fileId` that `knowledge_files/acceptance.rs::current` adds. */
/** A thread's guidance: a delivery's binding at its revision, or a selection seeded from the thread at the head. */
export interface ThreadGuidance {
  basis: "binding" | "selection";
  revision: string;
  decisions: AcceptedKnowledge[];
  method: AcceptedKnowledge[];
  /** What earlier work learned that matches the thread; each carries its text in `excerpt`. */
  lessons: (AcceptedKnowledge & { excerpt?: string; recorded?: string })[];
  vocabulary: AcceptedKnowledge[];
  detail?: string;
}

export interface AcceptedKnowledge {
  id: string;
  fileId: string;
  path: string;
  revision: string;
  type: string | null;
  title: string | null;
  status: string | null;
  appliesTo: string[];
  [field: string]: unknown;
}

/** A proposed knowledge file revision for this thread (`knowledge_files/acceptance.rs::proposals`). */
export interface KnowledgeProposal {
  fileId: string;
  revision: string;
  current: boolean;
  headRevision: string | null;
  applicability: string;
  file: { id: string; path: string; content: string };
  /** When this revision was published, and when and by whom it was accepted (`acceptance.rs` `proposals`). */
  proposedAt?: string | null;
  acceptedAt?: string | null;
  acceptedBy?: string | null;
}

/** The commit, preview and validation ids a delivery readback ties a preview or acceptance to. */
export interface BackendEvidence {
  validation_id?: string;
  commit_sha?: string;
  preview_id?: string;
  artifact_digest?: string;
}

/** The delivery readback a thread's detail carries; the server fills only the parts it has read. */
export interface ThreadBackend {
  inputsPending?: boolean;
  acceptanceEligible?: boolean;
  summary?: { status?: string };
  checkpoint?: { payload?: BackendEvidence };
  preview?: BackendEvidence & { state?: string; url?: string };
  acceptance?: { payload?: BackendEvidence };
  [field: string]: unknown;
}

/** The open thread's detail, kept for reload (`tab-cache.mjs`). Raise `version` when
 * `ThreadDetail` changes in a way an older kept copy cannot render (a new required field, a
 * renamed or retyped one), so a deploy drops older copies; a change that keeps old copies
 * renderable keeps it. */
export const THREAD_SLOT = {
  name: "thread",
  version: 1,
  valid: (kept: ThreadDetail) => typeof kept.orgId === "string" && Array.isArray(kept.messages) && Array.isArray(kept.discussions)
    && Array.isArray(kept.members) && Array.isArray(kept.records?.artifacts),
};

/** A thread as its own read, a command or a create gives it. */
export interface ThreadDetail extends ThreadFields {
  /** Holds placed from this thread that are in force (`thread_holds.rs`); absent when none. */
  holds?: ThreadHold[];
  /** The thread's list of remaining work; present only when its "more coming" line is a list. */
  moreComing?: import("./thread-timeline.mjs").MoreComing;
  approvedRevision: number | null;
  feedback: string;
  age: string;
  members: { id: string; name: string; role: string }[];
  messages: ThreadMessage[];
  permissions: Record<string, boolean>;
  records: {
    artifacts: ArtifactDetail[];
    prototypes: PrototypeDetail[];
    approvals: DeliveryRecord[];
    releases: DeliveryRecord[];
    events: unknown[];
    migrated: boolean;
  };
  jobs: { context: { id: string; label: string; url: string }[]; artifacts: never[]; build: unknown; secondApprover: string; signoffs: unknown[]; documentDrafts: unknown[] };
  lifecycle: ThreadLifecycle;
  discussions: DiscussionDetail[];
  /** The full team-work status (`team_work::status`), of which a summary carries the attention. */
  teamWork: TeamWorkStatus;
  backend?: ThreadBackend;
  signalIncidentId?: string;
  executionArtifactVersions?: unknown;
  executionBrief?: string;
  conversationId?: string | null;
  prototype?: Record<string, unknown> | null;
  acceptanceOperationId?: string | null;
  knowledgeProposals: KnowledgeProposal[];
  /** Whether the viewer may Close or Reopen the thread: its owner or a project admin. */
  closure?: { canClose: boolean };
  /** The thread this one follows from, when the viewer can read it. */
  followsFrom?: { id: string; title: string; studioUrl?: string } | null;
  /** Present only when the viewer can read the thread's project: every record of `guidance`, once each. */
  acceptedKnowledge?: AcceptedKnowledge[];
  /** What the thread really follows (`knowledge_files/guidance.rs`); the data Follows reads. */
  guidance?: ThreadGuidance;
  /** The local sessions working on the thread, from joining it; absent where Studio does not record them. */
  localSessions?: LocalSession[];
  /** The images and videos on its timeline, oldest first (`media/composer.rs::thread_media`). */
  media?: ThreadMedia[];
  /** The conversation with Chief that opened the thread (`projection.rs` `origin`); its id only
   * for a reader who may read it. Absent or null for a thread not opened from one. */
  origin?: { conversationId: string | null; at: string; by: string | null } | null;
  /** What happened around the thread, attributed (`thread_conversation.rs`); absent before it existed. */
  conversation?: import("./thread-timeline.mjs").ConversationEntry[];
  /** Whether the viewer follows the thread, and why. */
  following?: { subscribed: boolean; reason: string | null; since: string | null };
}

/** A member working on a thread from a local session (Claude Code, Codex) on a repository and branch. */
export interface LocalSession {
  memberId?: string;
  name?: string;
  repository?: string;
  branch?: string;
  /** When the session joined. */
  at?: string;
}

/** What a conversation is about when it is not a thread's own or a discussion. */
export interface ConversationObject {
  kind: "artifact" | "prototype" | "release";
  key: string;
  recordId: string;
}

/** A message in a conversation; a thread's messages keep their server fields. */
export type ConversationMessage = Pick<ThreadMessage, "author" | "text"> & Partial<ThreadMessage>;

/** A conversation in the thread list: a thread's own, one about an artifact, its prototype or its
 * release, or a discussion. */
export interface ConversationNode {
  id: string;
  ownerId: string;
  parentId: string | null;
  title: string;
  object: ConversationObject | null;
  messages: ConversationMessage[];
  handoff: string;
  recordIds: string[];
  workflowMessageCount?: number;
  /** The open conversation's agent conversation, from the thread's detail. */
  conversationId?: string | null;
}

/** A list row: its thread's summary with the conversation's identity, title and status. */
export interface ConversationRow extends ThreadSummary {
  ownerId: string;
  parentId: string | null;
  object: ConversationObject | null;
}
