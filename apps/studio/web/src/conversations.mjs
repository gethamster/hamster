import { lifecycleFor } from "./lifecycle.mjs";
import { lifecycleAttention } from "./lifecycle-attention.mjs";
import { displayTitle } from "./display-title.mjs";
/** Conversation ancestry is independent of workflow ownership and approvals. */
export const conversationsStorageKey = "studio-conversations-v1";
const text = (value, limit = 20000) =>
  typeof value === "string" && value.length <= limit;
const identifier = (value) => text(value, 4000) && value.trim().length > 0;
const resourceId = (ownerId, kind, key) =>
  `conversation:${JSON.stringify([ownerId, kind, key])}`;
/** A sent message's files as the thread projection lists them. */
const attachmentsOf = (value) => {
  if (value === undefined) return undefined;
  if (!Array.isArray(value) || value.length > 8 || !value.every((file) => file && identifier(file.id)
    && identifier(file.name) && identifier(file.mediaType) && Number.isSafeInteger(file.size)))
    throw Error("Invalid attachments");
  return value.map(({ id, name, mediaType, size }) => ({ id, name, mediaType, size }));
};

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
      const messages = node.messages.map((message) => {
        const attachments = message ? attachmentsOf(message.attachments) : undefined;
        if (
          !message ||
          !identifier(message.author) ||
          !text(message.text) ||
          (!message.text.trim() && !attachments?.length)
        )
          throw Error("Invalid message");
        const result = { author: message.author, text: message.text };
        for (const key of ["id", "authorId", "at", "sourceId", "destinationId", "deliveryId"]) {
          if (message[key] !== undefined) {
            if (!identifier(message[key])) throw Error("Invalid message field");
            result[key] = message[key];
          }
        }
        if (attachments?.length) result.attachments = attachments;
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
        !nodes.has(node.ownerId) ||
        nodes.get(node.ownerId).parentId !== null ||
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
export function encodeConversations(graph) {
  const decoded = decodeConversations(graph);
  if (!decoded) throw Error("Invalid conversation graph");
  return JSON.stringify(decoded);
}
export function createConversation(
  graph,
  { id, ownerId, parentId, title, handoff = "" },
) {
  if (
    parentId === null ||
    !graph.some((node) => node.id === parentId && node.ownerId === ownerId)
  )
    throw Error("Parent conversation not found");
  const next = [
    ...graph,
    {
      id,
      ownerId,
      parentId,
      title,
      object: null,
      messages: [],
      handoff,
      recordIds: [],
    },
  ];
  if (!decodeConversations(next)) throw Error("Invalid conversation");
  return next;
}
function resourceSpecs(item) {
  const records = item.records ?? {};
  const artifacts = (records.artifacts ?? []).map((record) => ({
    kind: "artifact",
    key: record.kind || record.id,
    record,
    title: record.title,
    handoff: record.body ?? "",
  }));
  const custom = (item.jobs?.artifacts ?? []).map((record) => ({
    kind: "artifact",
    key: `custom:${record.id}`,
    record,
    title: record.title,
    handoff: record.body ?? "",
  }));
  const prototypes = (records.prototypes ?? []).map((record) => ({
    kind: "prototype",
    key: "prototype",
    record,
    title: "Prototype",
    handoff: record.brief ?? item.brief ?? "",
  }));
  const releases = [
    ...(item.revision > 0 ? [{ id: "release", revision: -1 }] : []),
    ...(records.approvals ?? []),
    ...(records.releases ?? []),
  ].map((record) => ({
    kind: "release",
    key: "release",
    record,
    title: "Release",
    handoff: item.brief ?? "",
  }));
  return [...artifacts, ...custom, ...prototypes, ...releases].sort(
    (left, right) => (left.record.revision ?? 0) - (right.record.revision ?? 0),
  );
}
/** A server thread message keeps its identity, author id and time (for keys,
 * alignment and order), its forwarding address (for the "From …" link) and its files. */
function workflowMessage({ id, authorId, author, text, at, sourceId, destinationId, deliveryId, attachments }) {
  return {
    ...(id ? { id } : {}),
    ...(authorId ? { authorId } : {}),
    author,
    text,
    ...(at ? { at } : {}),
    ...(sourceId && destinationId && deliveryId ? { sourceId, destinationId, deliveryId } : {}),
    ...(attachments?.length ? { attachments } : {}),
  };
}
/** @param {string | null} [parentId] */
export function reconcileConversations(
  existingGraph,
  workflowItems,
  parentId = null,
) {
  let graph = decodeConversations(existingGraph);
  if (!graph) throw Error("Invalid conversation graph");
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
          messages: (item.messages ?? []).map(workflowMessage),
          workflowMessageCount: (item.messages ?? []).length,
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
                      ...(item.messages ?? []).map(workflowMessage),
                      ...node.messages,
                    ]
                  : [
                      ...node.messages,
                      ...(item.messages ?? [])
                        .slice(node.workflowMessageCount)
                        .map(workflowMessage),
                    ],
              workflowMessageCount: (item.messages ?? []).length,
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
export function conversationForRecord(graph, ownerId, kind, recordId) {
  return graph.find(
    (node) =>
      node.ownerId === ownerId &&
      node.object?.kind === kind &&
      (node.object.recordId === recordId || node.recordIds?.includes(recordId)),
  );
}
export function appendConversationMessage(graph, id, messageText) {
  if (
    !text(messageText) ||
    !messageText.trim() ||
    !graph.some((node) => node.id === id)
  )
    throw Error("Invalid conversation message");
  return graph.map((node) =>
    node.id === id
      ? {
          ...node,
          messages: [
            ...node.messages,
            { author: "You", text: messageText.trim() },
          ],
        }
      : node,
  );
}
export function sendConversationMessage(
  graph,
  { id, sourceId, destinationId, text: messageText },
) {
  if (
    !identifier(id) ||
    sourceId === destinationId ||
    !text(messageText) ||
    !messageText.trim() ||
    !graph.some((node) => node.id === sourceId) ||
    !graph.some((node) => node.id === destinationId)
  )
    throw Error("Invalid addressed message");
  if (
    graph.some((node) =>
      node.messages.some((message) => message.deliveryId === id),
    )
  )
    return graph;
  const message = {
    deliveryId: id,
    sourceId,
    destinationId,
    author: "You",
    text: messageText.trim(),
  };
  return graph.map((node) =>
    [sourceId, destinationId].includes(node.id)
      ? { ...node, messages: [...node.messages, { ...message }] }
      : node,
  );
}
export function loadConversations(storage) {
  try {
    return decodeConversations(storage.getItem(conversationsStorageKey)) ?? [];
  } catch {
    return [];
  }
}
export function saveConversations(storage, graph) {
  try {
    const encoded = encodeConversations(graph);
    const previous = storage.getItem(conversationsStorageKey);
    if (previous !== null && previous !== encoded) {
      const backupKey = `${conversationsStorageKey}:backup`;
      // Keep the first pre-migration/invalid snapshot recoverable across later writes.
      if (storage.getItem(backupKey) === null)
        storage.setItem(backupKey, previous);
    }
    if (previous !== null && !decodeConversations(previous)) return false;
    storage.setItem(conversationsStorageKey, encoded);
    return true;
  } catch {
    return false;
  }
}

function conversationState(node, owner, actorId) {
  const latest = node.messages.at(-1);
  if (latest?.destinationId === node.id && latest.sourceId !== node.id)
    return "Needs you";
  const attention = lifecycleAttention(owner.lifecycle || (owner.id === "DEMO-CALCULATOR" ? lifecycleFor(owner) : null), node.object?.kind,actorId);
  if (attention) return attention.state;
  if (node.parentId === null) return owner.state;
  if (node.object?.kind === "artifact") {
    const artifact = [...(owner.records?.artifacts||[]),...(owner.jobs?.artifacts||[])].find((item) =>
      node.recordIds.includes(item.id),
    );
    return artifact?.status === "pending" && (!actorId || artifact.reviews?.some(review=>review.reviewerId===actorId&&review.status==="pending") || !artifact.reviews && artifact.approverId===actorId)
      ? "Needs you"
      : ["approved", "draft"].includes(artifact?.status)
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
export function conversationRows(graph, items, actorId) {
  return graph.flatMap((node) => {
    const owner = items.find((item) => item.id === node.ownerId);
    if (!owner) return [];
    const parent = graph.find((item) => item.id === node.parentId);
    const artifact =
      node.object?.kind === "artifact"
        ? [
            ...(owner.records?.artifacts ?? []),
            ...(owner.jobs?.artifacts ?? []),
          ].find((item) => item.id === node.object.recordId)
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
        object: node.object,
        title,
        state: conversationState(node, owner,actorId),
        stage: lifecycleAttention(owner.lifecycle || (owner.id === "DEMO-CALCULATOR" ? lifecycleFor(owner) : null), node.object?.kind,actorId)?.stage ?? (
          node.messages.at(-1)?.destinationId === node.id
            ? "New message"
            : node.parentId === null
              ? owner.stage
              : node.object?.kind === "artifact"
                ? "Artifact"
                : node.object?.kind === "prototype"
                  ? "Prototype"
                  : node.object?.kind === "release"
                    ? "Release"
                    : "Discussion"),
        summary: parent?.title ?? owner.summary,
      },
    ];
  });
}
