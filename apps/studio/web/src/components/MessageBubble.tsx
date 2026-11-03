import type { ReactNode } from "react";
import "./chat.css";

/** One chat message: people get a bubble (`outgoing` for your own, right-aligned
 * with no visible label, as in v1); `assistant` replies render as plain prose
 * under the author label. */
export function MessageBubble({
  author,
  outgoing = false,
  assistant = false,
  children,
  actions,
}: {
  actions?: ReactNode;
  author: string;
  outgoing?: boolean;
  assistant?: boolean;
  children: ReactNode;
}) {
  const name = author.replace(/\s*·\s*demo$/i, "");
  return (
    <article
      className={`chat-message${outgoing ? " chat-message-outgoing" : ""}${assistant ? " chat-message-assistant" : ""}`}
    >
      {outgoing ? <>
        <span className="sr-only">{name}</span>
        {actions && <div className="chat-message-author">{actions}</div>}
      </> : <div className="chat-message-author">
        {name}
        {actions}
      </div>}
      <div className="chat-message-body" dir="auto">{children}</div>
    </article>
  );
}
