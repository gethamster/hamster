// The two shapes the server gives a thread. The thread list (`GET /api/v1/threads`,
// `workspace/list.rs`) gives a summary of each thread, read from stored state; a thread's own
// read and every command or create response (`workspace/projection.rs::project_thread`) give its
// detail, which adds a live refresh of the thread's execution. List rows read summaries only, so
// a row looks the same whether or not its thread is open.
import type { MessageAttachment } from "./components/MessageAttachments";
import type { UndeliveredMessage } from "./api";

export type ThreadKind = "goal" | "initiative" | "work";
export type ThreadPhase = "discovery" | "building" | "prototype" | "review" | "released";
/** The attention state a status maps to, as the filter tabs read it. */
export type AttentionState = "Needs you" | "Working" | "Done";

/** A thread message as people read it (`projection.rs::message`), with its forwarding address. */
export interface ThreadMessage {
  id: string;
  authorId: string;
  author: string;
  text: string;
  at: string;
  sourceId?: string;
  destinationId?: string;
  deliveryId?: string;
  attachments?: MessageAttachment[];
  /** Stored in the thread, but Chief did not receive it: the command to resend. */
  undelivered?: UndeliveredMessage;
}

/** What a thread's team work waits for (`team_work/attention.rs`), with the stage and state a
 * person sees for the thread. */
export interface TeamWorkAttention {
  stage: string;
  state: AttentionState;
  waitingFor: { kind: string; message?: string; actionRequired?: boolean; actorId?: string | null } | null;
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
  threadKind: ThreadKind;
  parentThreadIds: string[];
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
  teamWork: { attention: TeamWorkAttention };
  /** The latest thread message the viewer can read, if any. */
  lastMessage: ThreadMessage | null;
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
  versions: { id: string; checkpointId: string; revision: string; version: number; title: string | null; body: string; at: string }[];
  reviewEvents: { id: string; reviewerId: string | null; version: number; status: string; comment: string; at: string }[];
  conversationId: string | null;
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

/** A thread as its own read, a command or a create gives it. */
export interface ThreadDetail extends ThreadFields {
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
  teamWork: { attention: TeamWorkAttention; [field: string]: unknown };
  backend?: Record<string, unknown>;
  executionArtifactVersions?: unknown;
  executionBrief?: string;
  conversationId?: string | null;
  prototype?: Record<string, unknown> | null;
  acceptanceOperationId?: string | null;
  knowledgeProposals: unknown;
  acceptedKnowledge?: unknown;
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
