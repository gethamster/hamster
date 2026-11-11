import { CARD_WORDS, ackOutcome, ackPath, type MessageBody, type MessageCard } from "../../mcp-apps-cards.mjs";
import { StatusPill } from "@/components/StatusPill";
import { bridge } from "../bridge";
import { Actions, CardFrame, Heading, Section, useCardAction } from "./shared";

const INLINE_REPLIES = 2;

/** Re-reads the message, so the card and the model context show its real state. */
async function refresh(card: MessageCard) {
  bridge.showFollowUp(await bridge.callTool("read", { path: `messages/${card.messageId}` }));
}

/** The one primary action, "Got it", and where a written reply goes. */
function Acknowledge({ card }: { card: MessageCard }) {
  const { run, busy, locked, exit, notice } = useCardAction(CARD_WORDS.gettingIt);
  const acknowledge = () => run("ack", async () => {
    const result = await bridge.callTool("update", { path: ackPath(card) });
    const outcome = ackOutcome(result);
    if (outcome.done || outcome.refresh) await refresh(card);
    return outcome;
  });
  return <>
    {notice}
    {!exit && <Actions actions={[{ label: CARD_WORDS.gotIt, busyLabel: CARD_WORDS.gettingIt, primary: true, busy: busy !== null, disabled: locked, onClick: () => void acknowledge() }]} />}
    <p className="mcp-apps-muted">{CARD_WORDS.replyInChat}</p>
  </>;
}

function Replies({ replies }: { replies: MessageBody[] }) {
  if (!replies.length) return null;
  return <Section label={CARD_WORDS.replies}>
    {replies.map(reply => <div key={reply.messageId} className="mcp-apps-stack-tight">
      <p className="mcp-apps-muted" dir="auto">{reply.from.name}</p>
      <p className="mcp-apps-prose" dir="auto">{reply.body}</p>
    </div>)}
  </Section>;
}

function Recipients({ card }: { card: MessageCard }) {
  return <Section label={CARD_WORDS.recipients}>
    <ul className="mcp-apps-list">{card.recipients.map(person => <li key={person.memberId || person.name} dir="auto">
      {person.name} <StatusPill>{CARD_WORDS.recipientStates[person.state]}</StatusPill>
    </li>)}</ul>
  </Section>;
}

export function Message({ card, full }: { card: MessageCard; full: boolean }) {
  const sender = !card.yourState;
  const title = sender ? CARD_WORDS.messageSent : card.replyTo ? CARD_WORDS.messageReplyFrom(card.from.name) : CARD_WORDS.messageFrom(card.from.name);
  const replies = full ? card.replies : card.replies.slice(-INLINE_REPLIES);
  return <CardFrame full={full}>
    <Heading title={title} pill={sender ? undefined : CARD_WORDS.messageStates[card.yourState as keyof typeof CARD_WORDS.messageStates]} />
    <p className="mcp-apps-prose" dir="auto">{card.body}</p>
    {(sender || full) && <Recipients card={card} />}
    <Replies replies={replies} />
    {card.yourState === "pending" && <Acknowledge key={card.messageId} card={card} />}
  </CardFrame>;
}
