import type { ReactNode } from "react";
import "./chat.css";

export function MessageBubble({
  author,
  outgoing = false,
  children,
}: {
  author: string;
  outgoing?: boolean;
  children: ReactNode;
}) {
  return (
    <article
      className={`chat-message${outgoing ? " chat-message-outgoing" : ""}`}
    >
      <div className="chat-message-author">{author}</div>
      <p>{children}</p>
    </article>
  );
}
