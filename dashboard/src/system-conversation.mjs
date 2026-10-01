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
        m.text.length <= 4000,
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
