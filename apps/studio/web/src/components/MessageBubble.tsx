import type { ReactNode } from "react";
import "./chat.css";

/** One chat message: people get a bubble (`outgoing` for your own, right-aligned
 * with no visible label, as in v1); `assistant` replies render as plain prose
 * under the author label. `attachments` sit above the bubble, as in v1; a message
 * of only attachments passes no children and shows no empty bubble. */
export function MessageBubble({
  author,
  outgoing = false,
  assistant = false,
  children,
  actions,
  metadata,
  showAuthor = true,
  attachments,
  about,
  id,
}: {
  /** What the message is about, as a pill above the bubble (`AboutPill`). */
  about?: ReactNode;
  /** The element id a reply's pill scrolls to. */
  id?: string;
  actions?: ReactNode;
  metadata?: ReactNode;
  showAuthor?: boolean;
  author: string;
  outgoing?: boolean;
  assistant?: boolean;
  attachments?: ReactNode;
  children?: ReactNode;
}) {
  const name = author.replace(/\s*·\s*demo$/i, "");
  return (
    <article
      id={id}
      aria-label={showAuthor ? undefined : author}
      className={`chat-message${outgoing ? " chat-message-outgoing" : ""}${assistant ? " chat-message-assistant" : ""}`}
    >
      {(showAuthor || actions) && <div className={`chat-message-author${showAuthor ? "" : " chat-message-actions-only"}`}>
        {showAuthor && name}
        {showAuthor && metadata && <span className="chat-message-metadata"> · {metadata}</span>}
        {actions}
      </div>}
      {about}
      {attachments}
      {children != null && children !== false && <div className="chat-message-body" dir="auto">{children}</div>}
    </article>
  );
}
