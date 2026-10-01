import { useEffect, useRef, useState } from "react";
import { ChatComposer } from "./components/ChatComposer";
import { MessageBubble } from "./components/MessageBubble";
import { PageHeader } from "./components/PageHeader";
import {
  appendExchange,
  initialConversation,
  loadConversation,
  saveConversation,
} from "./system-conversation.mjs";
import "./system-conversation.css";

export function SystemConversation({ active }: { active: boolean }) {
  const [loaded] = useState(() => {
    try {
      return loadConversation(localStorage);
    } catch {
      return { conversation: initialConversation(), blocked: true };
    }
  });
  const [conversation, setConversation] = useState(loaded.conversation);
  const [blocked, setBlocked] = useState(loaded.blocked);
  const [error, setError] = useState("");
  const messages = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (blocked) return;
    try {
      if (!saveConversation(localStorage, conversation)) setBlocked(true);
    } catch {
      setBlocked(true);
    }
  }, [conversation, blocked]);
  useEffect(() => {
    if (active && messages.current) {
      messages.current.scrollTop = messages.current.scrollHeight;
    }
  }, [active, conversation.messages.length]);
  return (
    <section
      className="system-conversation"
      hidden={!active}
      aria-label="System conversation"
    >
      <PageHeader
        title="System"
        subtitle="Your primary agent. One ongoing conversation."
      />
      {blocked && (
        <p role="alert" className="system-save-error">
          This conversation couldn’t be loaded or saved. Existing data is
          preserved; new messages stay in this session.
        </p>
      )}
      <div
        className="system-messages"
        ref={messages}
        role="log"
        aria-label="Conversation"
        aria-live="polite"
      >
        {conversation.messages.length === 0 && (
          <p className="system-empty">What’s on your mind?</p>
        )}
        {conversation.messages.map(
          (message: { role: string; text: string }, index: number) => (
            <MessageBubble
              author={message.role === "user" ? "You" : "System"}
              outgoing={message.role === "user"}
              key={index}
            >
              {message.text}
            </MessageBubble>
          ),
        )}
      </div>
      <ChatComposer
        sticky
        label="Message System"
        value={conversation.draft}
        hint="Demo replies"
        error={error}
        textareaProps={{
          id: "system-message",
          placeholder: "Message System…",
          onChange: (event) =>
            setConversation({ ...conversation, draft: event.target.value }),
        }}
        onSubmit={() => {
          try {
            setConversation(appendExchange(conversation, conversation.draft));
            setError("");
          } catch (cause) {
            setError((cause as Error).message);
          }
        }}
      />
    </section>
  );
}
