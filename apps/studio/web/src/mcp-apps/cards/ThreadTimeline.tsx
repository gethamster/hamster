import { Fragment, type MouseEvent, type ReactNode } from "react";
import { History } from "lucide-react";
import { TimelineEventLine } from "../../TimelineEventLine";
import { foldedNodes } from "../../TimelineFold";
import { MediaCard } from "../../MediaCard";
import { MarkdownView } from "../../MarkdownView";
import { MessageBubble } from "@/components/MessageBubble";
import { AboutPill, ClampedText } from "@/components/MessageAbout";
import { HelpLabel } from "@/components/HelpLabel";
import { ClaimLabel } from "@/components/RemainingWork";
import { PickupNotes } from "@/components/PickupNotes";
import { CHAT_TIMESTAMP } from "@/components/ChatTimestamp";
import { TimelineRow, TimelineRun } from "@/components/TimelineRail";
import { inTimeOrder } from "../../timeline-order.mjs";
import { timestampBefore } from "../../chat-timestamp.mjs";
import { cardTimeline } from "../../thread-card-timeline.mjs";
import type { TimelineEvent } from "../../thread-timeline.mjs";
import type { ThreadCard } from "../../mcp-apps-cards.mjs";
import { bridge } from "../bridge";

/** Studio's links on the timeline are its own routes (`#thread=…`); a click opens them, or any outside link,
 * through the host from the thread's Studio origin, so nothing navigates the card. A plain `#fragment` (a
 * footnote) stays in place. */
function openThroughHost(event: MouseEvent, origin: string) {
  const link = (event.target as Element).closest?.("a[href]");
  const href = link?.getAttribute("href") ?? "";
  if (!href || /^#[\w-]*$/.test(href)) return;
  event.preventDefault();
  if (href.startsWith("#")) { if (origin) void bridge.open(`${origin}/${href}`); return; }
  void bridge.open(href);
}

/**
 * The thread as Studio's thread page tells it (`ThreadDetail.tsx` `Detail`), from the card's read: a line to
 * the earlier entries in Hamster when the read holds only the newest, then each person's message under its author
 * with the time between them, and what happened around them by time. Studio's composer, agent conversation and
 * panels stay in Studio: an open question says who it waits for and is answered in the host's chat.
 */
export function ThreadTimeline({ card }: { card: ThreadCard }) {
  const { earlier, messages, events, media } = cardTimeline(card.read, card.media.images);
  let origin = "";
  try { origin = new URL(card.studioUrl).origin; } catch { /* No Studio link: its routes stay unopened. */ }
  const open = () => { if (card.studioUrl) void bridge.open(card.studioUrl); };
  const placedAt = (index: number) => foldedNodes(inTimeOrder<{ at?: string | null; node: ReactNode; event?: TimelineEvent }>([
    ...events.filter(placed => placed.index === index)
      .map(placed => ({ at: placed.event.at, event: placed.event, node: <TimelineEventLine key={placed.event.key} event={placed.event} onOpenArtifact={open} /> })),
    ...media.filter(placed => placed.index === index)
      .map(placed => ({ at: placed.at, node: <MediaCard key={placed.card.key} card={placed.card} /> })),
  ]));
  return <section className="mcp-apps-timeline" aria-label="Conversation" onClickCapture={event => openThroughHost(event, origin)}>
    {earlier && card.studioUrl && <TimelineRun className="my-3">
      <TimelineRow key="earlier" system icon={<History aria-hidden="true" />}>
        <p className="timeline-event-line m-0"><a href={card.studioUrl} className="underline-offset-2 hover:underline">Earlier on this thread</a></p>
      </TimelineRow>
    </TimelineRun>}
    {messages.map((message, index) => {
      const previous = messages[index - 1];
      const timestamp = timestampBefore(message.at, previous?.at);
      return <Fragment key={message.id}>
        {placedAt(index)}
        {timestamp && <p className={CHAT_TIMESTAMP} role="separator"><time dateTime={message.at}>{timestamp}</time></p>}
        <MessageBubble id={message.id} author={message.author} outgoing={message.outgoing} showAuthor
          about={message.about || message.help || message.claim ? <>
            {message.help ? <HelpLabel help={message.help} /> : null}
            {message.claim ? <ClaimLabel item={message.claim} /> : null}
            {message.about ? <AboutPill about={message.about} onOpenArtifact={open} /> : null}
          </> : undefined}
          footer={message.pickedUp?.length ? <PickupNotes pickups={message.pickedUp} outgoing={message.outgoing} /> : undefined}
          attachments={message.media ? <MediaCard card={message.media} bare /> : undefined}>
          {message.text ? <ClampedText><MarkdownView compact frontmatter={false} content={message.text} /></ClampedText> : undefined}
        </MessageBubble>
      </Fragment>;
    })}
    {placedAt(messages.length)}
  </section>;
}
