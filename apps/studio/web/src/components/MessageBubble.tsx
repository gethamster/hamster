import type { ReactNode } from "react";
import { cn } from "cn";

/** One chat message: people get a bubble (`outgoing` for your own, right-aligned), with the author's
 * label above it; `assistant` replies render as plain prose under the label. `about` (a pill naming the
 * change, document or message) and `attachments` sit between the label and the bubble; a message of only
 * attachments passes no children and shows no empty bubble. The `chat-message*` classes are hooks for
 * tests and the MCP index's per-bot skins, not styles. */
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
      className={cn(
        "chat-message group/message relative mb-6 flex w-fit max-w-[85%] flex-col items-start gap-1.5",
        outgoing && "chat-message-outgoing ml-auto items-end",
        assistant && "chat-message-assistant w-full max-w-[95%]",
      )}
    >
      {(showAuthor || actions) && (
        <div
          className={cn(
            "chat-message-author flex min-h-5 max-w-full items-center gap-1.5 px-3.5 text-xs font-medium text-muted-foreground",
            assistant && "px-0",
            !showAuthor && "chat-message-actions-only absolute top-0 min-h-0 px-1",
            !showAuthor && (outgoing ? "right-full" : "left-full"),
          )}
        >
          {outgoing && actions}
          {showAuthor && <span className={cn("min-w-0 break-words", outgoing && "text-right")}>{name}</span>}
          {showAuthor && metadata && <span className="chat-message-metadata font-normal break-words">· {metadata}</span>}
          {!outgoing && actions}
        </div>
      )}
      {about}
      {attachments}
      {children != null && children !== false && (
        <div
          className={cn(
            "chat-message-body max-w-full rounded-bubble bg-secondary px-3.5 py-2 text-sm whitespace-pre-wrap text-foreground shadow-xs wrap-anywhere",
            assistant && "rounded-none bg-transparent p-0 shadow-none",
          )}
          dir="auto"
        >
          {children}
        </div>
      )}
    </article>
  );
}
