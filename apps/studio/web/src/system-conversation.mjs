import { lifecycleFor } from "./lifecycle.mjs";
const MAX_SNAPSHOT = 2100000;
export const conversationKey = "system-primary-conversation-v1";
export const initialConversation = () => ({
  version: 1,
  messages: [],
  draft: "",
});

function valid(value) {
  return (
    value?.version === 1 &&
    (value.statusExample === undefined || value.statusExample === "calculator-v1") &&
    typeof value.draft === "string" &&
    value.draft.length <= 4000 &&
    Array.isArray(value.messages) &&
    value.messages.length <= 500 &&
    value.messages.length % 2 === 0 &&
    value.messages.every(
      (m, i) =>
        m &&
        m.role === (i % 2 ? "assistant" : "user") &&
        typeof m.text === "string" &&
        m.text.trim().length > 0 &&
        m.text.length <= 4000 &&
        (m.thread === undefined || (m.role === "assistant" &&
          typeof m.thread?.id === "string" && m.thread.id.length > 0 && m.thread.id.length <= 200 &&
          typeof m.thread.title === "string" && m.thread.title.trim().length > 0 && m.thread.title.length <= 120)),
    )
  );
}
export function appendExchange(conversation, text) {
  if (!valid(conversation))
    throw new Error("This conversation cannot be read.");
  if (typeof text !== "string" || !text.trim() || text.length > 4000)
    throw new Error("Enter a message of up to 4,000 characters.");
  if (conversation.messages.length >= 500)
    throw new Error("This demo conversation has reached its message limit.");
  const next = {
    ...conversation,
    draft: "",
    messages: [
      ...conversation.messages,
      { role: "user", text: text.trim() },
      {
        role: "assistant",
        text: "This is a demo reply; the primary agent is not connected yet.",
      },
    ],
  };
  if (JSON.stringify(next).length > MAX_SNAPSHOT)
    throw new Error("This demo conversation has reached its storage limit.");
  return next;
}
export function loadConversation(storage) {
  try {
    const raw = storage.getItem(conversationKey);
    if (raw === null)
      return { conversation: initialConversation(), blocked: false };
    const value = raw.length <= MAX_SNAPSHOT ? JSON.parse(raw) : null;
    if (valid(value)) return { conversation: value, blocked: false };
  } catch {
    /* Return an explicit blocked state without replacing storage. */
  }
  return { conversation: initialConversation(), blocked: true };
}
export function saveConversation(storage, conversation) {
  try {
    if (!valid(conversation) || loadConversation(storage).blocked) return false;
    const raw = JSON.stringify(conversation);
    if (raw.length > MAX_SNAPSHOT) return false;
    storage.setItem(conversationKey, raw);
    return true;
  } catch {
    return false;
  }
}

/** A one-time local exchange captures the same lifecycle state shown in the thread. */
export function seedCalculatorExchange(conversation, threads) {
  if (!valid(conversation) || conversation.statusExample || conversation.messages.length > 498) return conversation;
  const thread = threads.find(item => item.id === "DEMO-CALCULATOR");
  if (!thread) return conversation;
  const lifecycle = lifecycleFor(thread);
  const version = lifecycle.versions.find(item => item.id === lifecycle.currentVersionId);
  if (!version) return conversation;
  const number = `v${version.number}`;
  const release = {
    "verified": `${number} passed its release smoke checks.`,
    "verifying": `${number} is deployed; its smoke checks are still running.`,
    "recovery-required": `${number} deployed, but its smoke checks failed. It needs recovery before it can be considered complete.`,
    "deploying": `${number} is deploying. Smoke verification comes next.`,
    "held": `${number} is approved and ready, but the release is held.`,
    "ready": `${number} is ready for a manual release.`,
  };
  const preview = {
    "preparing": `${number} is preparing its preview. It still needs fresh approval before release.`,
    "updating": `${number} is updating its preview. The updated result still needs to be checked.`,
    "failed": `${number}'s preview failed. The failure needs to be fixed before review and release.`,
    "ready": `${number}'s preview is ready. Release is waiting for the required checks and approvals.`,
  };
  const pending = lifecycle.questions.find(item => item.status === "open" && (item.versionId === version.id || version.dependencies?.questionIds.includes(item.id)));
  const assignee = pending && thread.members?.find(item => item.id === pending.assigneeId);
  const text = `${release[lifecycle.release.status] || preview[version.preview.status]}${pending ? ` ${assignee?.name === "You" ? "You have" : `${assignee?.name || "The thread owner"} has`} a question to answer: ${pending.text}` : ""}`.slice(0, 4000);
  const next = {...conversation, statusExample: "calculator-v1", messages: [
    ...conversation.messages,
    {role: "user", text: "How’s the calculator thread going?"},
    {role: "assistant", text, thread: {id: thread.id, title: thread.title.slice(0, 120)}},
  ]};
  return valid(next) && JSON.stringify(next).length <= MAX_SNAPSHOT ? next : conversation;
}
