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
  showAuthor = true,
}: {
  actions?: ReactNode;
  metadata?: ReactNode;
  showAuthor?: boolean;
  author: string;
  outgoing?: boolean;
  assistant?: boolean;
  children: ReactNode;
}) {
  return (
    <article
      aria-label={showAuthor ? undefined : author}
      className={`chat-message${outgoing ? " chat-message-outgoing" : ""}${assistant ? " chat-message-assistant" : ""}`}
    >
      {(showAuthor || actions) && <div className={`chat-message-author${showAuthor ? "" : " chat-message-actions-only"}`}>
        {showAuthor && author.replace(/\s*·\s*demo$/i, "")}
        {showAuthor && metadata && <span className="chat-message-metadata"> · {metadata}</span>}
        {actions}
      </div>}
      <p>{children}</p>
    </article>
  );
}
