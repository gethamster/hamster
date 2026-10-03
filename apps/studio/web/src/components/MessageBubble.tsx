import type { ReactNode } from "react";
import "./chat.css";

export function MessageBubble({
  author,
  outgoing = false,
  children,
  actions,
}: {
  actions?: ReactNode;
  author: string;
  outgoing?: boolean;
  children: ReactNode;
}) {
  return (
    <article
      className={`chat-message${outgoing ? " chat-message-outgoing" : ""}`}
    >
      <div className="chat-message-author">
        {author.replace(/\s*·\s*demo$/i, "")}
        {actions}
      </div>
      <p>{children}</p>
    </article>
  );
}
