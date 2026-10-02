import { MessagesSquare } from "lucide-react";
import { ArtifactMessageLinks } from "./components/ArtifactMessageLinks";
import { createThread } from "./workflow.mjs";
import { useEffect, useRef, useState } from "react";
import { ChatComposer } from "./components/ChatComposer";
import { MessageBubble } from "./components/MessageBubble";
import { PageContent } from "./components/PageContent";
import {
  appendExchange,
  initialConversation,
  loadConversation,
  saveConversation,
  seedCalculatorExchange,
} from "./system-conversation.mjs";
import "./system-conversation.css";

export function SystemConversation({ active, threads, onOpenThread }: {
  active: boolean;
  threads: ReturnType<typeof createThread>[];
  onOpenThread: (id: string) => void;
}) {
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
    if (active && !blocked) setConversation((previous: ReturnType<typeof initialConversation>) => seedCalculatorExchange(previous, threads));
  }, [active, blocked, threads]);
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
    <PageContent
      width="conversation"
      className="system-conversation"
      hidden={!active}
      aria-label="Chief conversation"
    >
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
          (message: { role: string; text: string; thread?: {id: string; title: string} }, index: number) => (
            <MessageBubble
              author={message.role === "user" ? "You" : "Chief"}
              outgoing={message.role === "user"}
              key={index}
            >
              {message.text}
              {message.thread && threads.some(thread => thread.id === message.thread!.id) &&
                <ArtifactMessageLinks files={[message.thread]} icon={MessagesSquare} onOpen={onOpenThread} />}
            </MessageBubble>
          ),
        )}
      </div>
      <ChatComposer
        sticky
        label="Message Chief"
        value={conversation.draft}
        error={error}
        textareaProps={{
          id: "system-message",
          placeholder: "Message Chief…",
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
    </PageContent>
  );
}
