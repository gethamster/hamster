import type { ReactNode } from "react";
import "./chat.css";

/** One chat message: people get a bubble (`outgoing` for your own, right-aligned);
 * `assistant` replies render as plain prose under the author label. */
export function MessageBubble({
  author,
  outgoing = false,
  assistant = false,
  children,
  actions,
  metadata,
}: {
  actions?: ReactNode;
  metadata?: ReactNode;
  author: string;
  outgoing?: boolean;
  assistant?: boolean;
  children: ReactNode;
}) {
  return (
    <article
      className={`chat-message${outgoing ? " chat-message-outgoing" : ""}${assistant ? " chat-message-assistant" : ""}`}
    >
      <div className="chat-message-author">
        {author.replace(/\s*·\s*demo$/i, "")}
        {metadata && <span className="chat-message-metadata"> · {metadata}</span>}
        {actions}
      </div>
      <p>{children}</p>
    </article>
  );
}
