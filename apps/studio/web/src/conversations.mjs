// @ts-check
/** @import { ConversationMessage, ConversationNode, ConversationObject, ConversationRow, AttentionState, ThreadDetail, ThreadSummary } from "./thread-shapes" */
import { displayTitle } from "./display-title.mjs";
/** Conversation ancestry is independent of workflow ownership and approvals. */
/** @param {unknown} value @returns {value is string} */
const text = (value, limit = 20000) =>
  typeof value === "string" && value.length <= limit;
/** @param {unknown} value @returns {value is string} */
const identifier = (value) => text(value, 4000) && value.trim().length > 0;
/** @param {string} ownerId @param {string} kind @param {string} key */
const resourceId = (ownerId, kind, key) =>
  `conversation:${JSON.stringify([ownerId, kind, key])}`;
/** A sent message's files as the thread projection lists them.
 * @param {any} value */
const attachmentsOf = (value) => {
  if (value === undefined) return undefined;
  if (!Array.isArray(value) || value.length > 8 || !value.every((file) => file && identifier(file.id)
    && identifier(file.name) && identifier(file.mediaType) && Number.isSafeInteger(file.size)))
    throw Error("Invalid attachments");
  return value.map(({ id, name, mediaType, size }) => ({ id, name, mediaType, size }));
};
/** The media items a sent message refers to (`media/composer.rs`), as ids.
 * @param {any} value */
const mediaIdsOf = (value) => {
  if (value === undefined) return undefined;
  if (!Array.isArray(value) || value.length > 8 || !value.every(identifier)) throw Error("Invalid media");
  return [...value];
};

/** The original command of a message Chief did not receive; resending it unchanged
 * (same operation ID) retries the delivery.
 * @param {any} value */
const undeliveredOf = (value) => {
  if (value === undefined) return undefined;
  if (!value || !identifier(value.operationId) || !identifier(value.action) || typeof value.payload !== "object")
    throw Error("Invalid undelivered message");
  const { operationId, expectedVersion, action, payload } = value;
  return { operationId, expectedVersion: expectedVersion ?? null, action, payload };
};

/** A stored conversation graph, or null when it is not a valid one.
 * @param {unknown} raw
 * @returns {ConversationNode[] | null} */
export function decodeConversations(raw) {
  try {
    const input = typeof raw === "string" ? JSON.parse(raw) : raw;
    if (!Array.isArray(input) || input.length > 10000) return null;
    const graph = input.map((node) => {
      if (
        !node ||
        !identifier(node.id) ||
        !identifier(node.ownerId) ||
        !identifier(node.title) ||
        !(node.parentId === null || identifier(node.parentId)) ||
        !text(node.handoff ?? "") ||
        !Array.isArray(node.messages) ||
        node.messages.length > 10000
      )
        throw Error("Invalid conversation");
      if (
        node.workflowMessageCount !== undefined &&
        (!Number.isSafeInteger(node.workflowMessageCount) ||
          node.workflowMessageCount < 0)
      )
        throw Error("Invalid workflow message count");
      const object = node.object;
      if (
        object !== null &&
        (!object ||
          !["artifact", "prototype", "release"].includes(object.kind) ||
          !identifier(object.key) ||
          !identifier(object.recordId))
      )
        throw Error("Invalid object");
      const messages = node.messages.map((/** @type {any} */ message) => {
        const attachments = message ? attachmentsOf(message.attachments) : undefined;
        const mediaIds = message ? mediaIdsOf(message.mediaIds) : undefined;
        if (
          !message ||
          !identifier(message.author) ||
          !text(message.text) ||
          (!message.text.trim() && !attachments?.length && !mediaIds?.length)
        )
          throw Error("Invalid message");
        /** @type {ConversationMessage} */
        const result = { author: message.author, text: message.text };
        for (const key of /** @type {const} */ (["id", "authorId", "at", "operationId", "sourceId", "destinationId", "deliveryId"])) {
          if (message[key] !== undefined) {
            if (!identifier(message[key])) throw Error("Invalid message field");
            result[key] = message[key];
          }
        }
        if (attachments?.length) result.attachments = attachments;
        if (mediaIds?.length) result.mediaIds = mediaIds;
        const undelivered = undeliveredOf(message.undelivered);
        if (undelivered) result.undelivered = undelivered;
        return result;
      });
      const recordIds = node.recordIds ?? (object ? [object.recordId] : []);
      if (
        !Array.isArray(recordIds) ||
        recordIds.length > 10000 ||
        !recordIds.every(identifier)
      )
        throw Error("Invalid records");
      return {
        ...(node.workflowMessageCount !== undefined
          ? { workflowMessageCount: node.workflowMessageCount }
          : {}),
        id: node.id,
        ownerId: node.ownerId,
        parentId: node.parentId,
        title: node.title,
        object: object
          ? { kind: object.kind, key: object.key, recordId: object.recordId }
          : null,
        messages,
        handoff: node.handoff ?? "",
        recordIds: [...new Set(recordIds)],
      };
    });
    const nodes = new Map(graph.map((node) => [node.id, node]));
    if (nodes.size !== graph.length) return null;
    for (const node of graph) {
      if (
        nodes.get(node.ownerId)?.parentId !== null ||
        (node.parentId === null && node.id !== node.ownerId)
      )
        return null;
      for (const message of node.messages) {
        const addressed = [
          message.sourceId,
          message.destinationId,
          message.deliveryId,
        ].filter(Boolean).length;
        if (
          addressed &&
          (addressed !== 3 ||
            !nodes.has(message.sourceId) ||
            !nodes.has(message.destinationId) ||
            message.sourceId === message.destinationId ||
            ![message.sourceId, message.destinationId].includes(node.id))
        )
          return null;
      }
      const seen = new Set([node.id]);
      let parentId = node.parentId;
      while (parentId !== null) {
        const parent = nodes.get(parentId);
        if (!parent || parent.ownerId !== node.ownerId || seen.has(parentId))
          return null;
        seen.add(parentId);
        parentId = parent.parentId;
      }
    }
    return graph;
  } catch {
    return null;
  }
}
/** The conversations a thread's records start, from its summary: one per artifact kind, the
 * prototype's (over its stored versions) and, once the thread has a revision, the release's.
 * Release and approval records are read live with the thread's detail, so no row names them;
 * `conversationForRecord` finds the release's conversation by its kind.
 * @param {ThreadSummary} item */
function resourceSpecs(item) {
  /** @type {{ kind: ConversationObject["kind"], key: string, record: { id: string, revision?: number, path?: string | null }, title: string | null, handoff: string }[]} */
  const specs = [
    ...item.records.artifacts.map((record) => ({
      kind: /** @type {const} */ ("artifact"),
      key: record.kind || record.id,
      record,
      title: record.title,
      handoff: "",
    })),
    ...item.records.prototypes.map((record) => ({
      kind: /** @type {const} */ ("prototype"),
      key: "prototype",
      record,
      title: "Prototype",
      handoff: record.brief ?? item.brief,
    })),
    ...(item.revision > 0
      ? [{ kind: /** @type {const} */ ("release"), key: "release", record: { id: "release", revision: -1 }, title: "Release", handoff: item.brief }]
      : []),
  ];
  return specs.sort(
    (left, right) => (left.record.revision ?? 0) - (right.record.revision ?? 0),
  );
}
/** A server thread message keeps its identity, author id and time (for keys,
 * alignment and order), the operation ID that stored it (for its sender's pending copy),
 * its forwarding address (for the "From …" link), its files and the media it refers to.
 * @param {ConversationMessage} message
 * @returns {ConversationMessage} */
function workflowMessage({ id, authorId, author, text, at, operationId, sourceId, destinationId, deliveryId, attachments, mediaIds, undelivered }) {
  return {
    ...(id ? { id } : {}),
    ...(authorId ? { authorId } : {}),
    author,
    text,
    ...(at ? { at } : {}),
    ...(operationId ? { operationId } : {}),
    ...(sourceId && destinationId && deliveryId ? { sourceId, destinationId, deliveryId } : {}),
    ...(attachments?.length ? { attachments } : {}),
    ...(mediaIds?.length ? { mediaIds } : {}),
    ...(undelivered ? { undelivered } : {}),
  };
}
/** A thread's or discussion's messages: the full transcript of a thread detail, or just the
 * latest message of a list summary (enough for its row's "Needs you" and "New message").
 * @param {{ messages?: ConversationMessage[], lastMessage?: ConversationMessage | null }} value
 * @returns {ConversationMessage[]} */
export function conversationMessages(value) {
  return value.messages ?? (value.lastMessage ? [value.lastMessage] : []);
}
/** The list's conversations, from the threads' summaries, added to an existing graph.
 * @param {unknown} existingGraph
 * @param {ThreadSummary[]} workflowItems
 * @param {string | null} [parentId]
 * @returns {ConversationNode[]} */
export function reconcileConversations(
  existingGraph,
  workflowItems,
  parentId = null,
) {
  const decoded = decodeConversations(existingGraph);
  if (!decoded) throw Error("Invalid conversation graph");
  let graph = decoded;
  for (const item of workflowItems) {
    if (!graph.some((node) => node.id === item.id))
      graph = [
        ...graph,
        {
          id: item.id,
          ownerId: item.id,
          parentId: null,
          title: item.title,
          object: null,
          messages: conversationMessages(item).map(workflowMessage),
          workflowMessageCount: conversationMessages(item).length,
          handoff: "",
          recordIds: [],
        },
      ];
    else
      graph = graph.map((node) =>
        node.id === item.id
          ? {
              ...node,
              title: item.title,
              messages:
                node.workflowMessageCount === undefined
                  ? [
                      ...conversationMessages(item).map(workflowMessage),
                      ...node.messages,
                    ]
                  : [
                      ...node.messages,
                      ...conversationMessages(item)
                        .slice(node.workflowMessageCount)
                        .map(workflowMessage),
                    ],
              workflowMessageCount: conversationMessages(item).length,
            }
          : node,
      );
    for (const spec of resourceSpecs(item)) {
      const id = resourceId(item.id, spec.kind, spec.key);
      const existing = graph.find((node) => node.id === id);
      const object = {
        kind: spec.kind,
        key: spec.key,
        recordId: spec.record.id,
      };
      const validParent = graph.find(
        (node) => node.id === parentId && node.ownerId === item.id,
      );
      graph = existing
        ? graph.map((node) =>
            node.id === id
              ? {
                  ...node,
                  object,
                  title: displayTitle({ title: spec.title, path: spec.record.path }, spec.kind).replace(
                    /\s*·\s*v\d+\s*$/i,
                    "",
                  ),
                  recordIds: [...new Set([...node.recordIds, spec.record.id])],
                }
              : node,
          )
        : [
            ...graph,
            {
              id,
              ownerId: item.id,
              parentId: validParent?.id ?? item.id,
              title: displayTitle({ title: spec.title, path: spec.record.path }, spec.kind).replace(/\s*·\s*v\d+\s*$/i, ""),
              object,
              messages: [],
              handoff: spec.handoff.slice(0, 20000),
              recordIds: [spec.record.id],
            },
          ];
    }
  }
  return graph;
}

/** The resource a conversation's messages are about: its artifact, else its thread, which a
 * thread's own conversation, its prototype's and its release's all name; a discussion is its own.
 * @param {ConversationNode | undefined} node
 * @returns {string} */
export function conversationResource(node) {
  if (!node) throw new Error("This thread is no longer available. Choose another thread.");
  if (node.object?.kind === "artifact") return node.object.recordId;
  if (node.object) return node.ownerId;
  return node.id;
}

/** The conversation a record belongs to. A thread has at most one prototype and one release
 * conversation, so those are found by kind: the detail's release and approval records, which
 * the list's graph does not name, open the release's conversation.
 * @param {ConversationNode[]} graph
 * @param {string} ownerId
 * @param {string} kind
 * @param {string} recordId */
export function conversationForRecord(graph, ownerId, kind, recordId) {
  return graph.find(
    (node) =>
      node.ownerId === ownerId &&
      node.object?.kind === kind &&
      (kind !== "artifact" || node.object.recordId === recordId || node.recordIds.includes(recordId)),
  );
}
/** The open conversation with its content from its thread's detail: the thread's full
 * transcript (its prototype's and release's conversations show it too), an artifact's own
 * messages and body, a discussion's messages and agent conversation, and every record of a
 * prototype's or release's kind, so a record the detail opens is the one selected.
 * @param {ConversationNode} node
 * @param {ThreadDetail} detail
 * @returns {ConversationNode} */
export function conversationContent(node, detail) {
  const object = node.object;
  if (object?.kind === "artifact") {
    const record = detail.records.artifacts.find((item) => item.id === object.recordId);
    return { ...node, messages: record?.messages ?? [], handoff: record?.body ?? node.handoff };
  }
  const transcript = detail.messages.map(workflowMessage);
  if (object) {
    const records = object.kind === "prototype" ? detail.records.prototypes : [...detail.records.approvals, ...detail.records.releases];
    return { ...node, messages: transcript, recordIds: [...new Set([...node.recordIds, ...records.map((record) => record.id)])] };
  }
  if (node.id === detail.id) return { ...node, messages: transcript };
  const discussion = detail.discussions.find((item) => item.id === node.id);
  return discussion ? { ...node, messages: discussion.messages, conversationId: discussion.conversationId } : node;
}
/** A row's attention state, from its thread's summary.
 * @param {ConversationNode} node
 * @param {ThreadSummary} owner
 * @param {string} [actorId]
 * @returns {AttentionState} */
function conversationState(node, owner, actorId) {
  const latest = node.messages.at(-1);
  if (latest?.destinationId === node.id && latest.sourceId !== node.id)
    return "Needs you";
  if (node.parentId === null) return owner.state;
  if (node.object?.kind === "artifact") {
    const artifact = owner.records.artifacts.find((item) =>
      node.recordIds.includes(item.id),
    );
    return artifact?.status === "pending" && (!actorId || artifact.reviews.some(review=>review.reviewerId===actorId&&review.status==="pending"))
      ? "Needs you"
      : artifact?.status === "approved" || artifact?.status === "draft"
        ? "Done"
        : "Working";
  }
  if (node.object?.kind === "prototype")
    return owner.phase === "released"
      ? "Done"
      : owner.phase === "prototype"
        ? "Needs you"
        : "Working";
  if (node.object?.kind === "release")
    return owner.phase === "released"
      ? "Done"
      : owner.phase === "review"
        ? "Needs you"
        : "Working";
  return "Working";
}
/** The list's rows, one per conversation, each with its thread's summary and its own status.
 * Rows read summaries only, so a row looks the same whether or not its thread is open.
 * @param {ConversationNode[]} graph
 * @param {ThreadSummary[]} items
 * @param {string} [actorId]
 * @returns {ConversationRow[]} */
export function conversationRows(graph, items, actorId) {
  return graph.flatMap((node) => {
    const owner = items.find((item) => item.id === node.ownerId);
    if (!owner) return [];
    const parent = graph.find((item) => item.id === node.parentId);
    const object = node.object;
    const artifact =
      object?.kind === "artifact"
        ? owner.records.artifacts.find((item) => item.id === object.recordId)
        : null;
    const title = (artifact ? displayTitle(artifact, node.title) : node.title).replace(
      /\s*·\s*v\d+\s*$/i,
      "",
    );
    return [
      {
        ...owner,
        id: node.id,
        ownerId: node.ownerId,
        parentId: node.parentId,
        object,
        title,
        state: conversationState(node, owner, actorId),
        stage: node.messages.at(-1)?.destinationId === node.id
          ? "New message"
          : node.parentId === null
            ? owner.stage
            : object?.kind === "artifact"
              ? "Artifact"
              : object?.kind === "prototype"
                ? "Prototype"
                : object?.kind === "release"
                  ? "Release"
                  : "Discussion",
        summary: parent?.title ?? owner.summary,
      },
    ];
  });
}
