import { useEffect, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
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
  const bottom = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (blocked) return;
    try {
      if (!saveConversation(localStorage, conversation)) setBlocked(true);
    } catch {
      setBlocked(true);
    }
  }, [conversation, blocked]);
  useEffect(() => {
    if (active) bottom.current?.scrollIntoView({ block: "nearest" });
  }, [active, conversation.messages.length]);
  return (
    <section
      className="system-conversation"
      hidden={!active}
      aria-label="System conversation"
    >
      <header>
        <h1>System</h1>
        <p>Your primary agent. One ongoing conversation.</p>
      </header>
      {blocked && (
        <p role="alert" className="system-save-error">
          This conversation couldn’t be loaded or saved. Existing data is
          preserved; new messages stay in this session.
        </p>
      )}
      <div
        className="system-messages"
        role="log"
        aria-label="Conversation"
        aria-live="polite"
      >
        {conversation.messages.length === 0 && (
          <p className="system-empty">What’s on your mind?</p>
        )}
        {conversation.messages.map(
          (message: { role: string; text: string }, index: number) => (
            <article className={`system-message ${message.role}`} key={index}>
              <strong>{message.role === "user" ? "You" : "System"}</strong>
              <p>{message.text}</p>
            </article>
          ),
        )}
        <div ref={bottom} />
      </div>
      <form
        className="system-composer"
        onSubmit={(event) => {
          event.preventDefault();
          try {
            setConversation(appendExchange(conversation, conversation.draft));
            setError("");
          } catch (cause) {
            setError((cause as Error).message);
          }
        }}
      >
        <label className="sr-only" htmlFor="system-message">
          Message System
        </label>
        <textarea
          id="system-message"
          placeholder="Message System…"
          maxLength={4000}
          rows={3}
          value={conversation.draft}
          onChange={(event) =>
            setConversation({ ...conversation, draft: event.target.value })
          }
        />
        <div>
          <span>Demo replies</span>
          <Button type="submit" disabled={!conversation.draft.trim()}>
            Send
          </Button>
        </div>
        {error && <p role="alert">{error}</p>}
      </form>
    </section>
  );
}
