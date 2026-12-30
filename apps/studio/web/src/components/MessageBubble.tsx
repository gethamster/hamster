import type { ReactNode } from "react";
import { cn } from "cn";

/** One chat message: people get a bubble (`outgoing` for your own, right-aligned), with the author's
 * label above it; `assistant` replies render as plain prose under the label. `about` (a pill naming the
 * change, document or message) and `attachments` sit between the label and the bubble, and `footer` under it; a message of only
 * attachments passes no children and shows no empty bubble. The `chat-message*` classes are hooks for
 * tests and the MCP index's per-bot skins, not styles. */
export function MessageBubble({
  author,
  outgoing = false,
  assistant = false,
  children,
  actions,
  showAuthor = true,
  attachments,
  about,
  footer,
  id,
  messageIndex,
  highlighted = false,
}: {
  /** Quiet lines under the bubble, such as what agents did with it (`PickupNotes`). */
  footer?: ReactNode;
  /** What the message is about, as a pill above the bubble (`AboutPill`). */
  about?: ReactNode;
  /** The element id a reply's pill or milestone jump scrolls to. */
  id?: string;
  /** Stable index in the displayed conversation list for non-virtualized jumps. */
  messageIndex?: number;
  /** Briefly highlight the bubble after a programmatic jump-to-milestone. */
  highlighted?: boolean;
  actions?: ReactNode;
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
      tabIndex={id ? -1 : undefined}
      data-message-id={id}
      data-message-index={messageIndex}
      data-highlighted={highlighted ? "true" : undefined}
      aria-label={showAuthor ? undefined : author}
      className={cn(
        "chat-message group/message relative mb-6 flex w-fit max-w-[85%] flex-col items-start gap-1.5 transition-colors",
        outgoing && "chat-message-outgoing ml-auto items-end",
        assistant && "chat-message-assistant w-full max-w-[95%]",
        highlighted && "rounded-panel bg-surface-subtle p-2 ring-1 ring-info",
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
          {showAuthor && <span className={cn("min-w-0 truncate", outgoing && "text-right")}>{name}</span>}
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
      {footer}
    </article>
  );
}
