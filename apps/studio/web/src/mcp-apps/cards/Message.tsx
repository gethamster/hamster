import { useRef, useState, type FormEvent } from "react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { CARD_WORDS, ackOutcome, ackPath, messageReplyPath, type MessageBody, type MessageCard } from "../../mcp-apps-cards.mjs";
import { StatusPill } from "@/components/StatusPill";
import { bridge } from "../bridge";
import { Actions, CardFrame, Heading, Section, useCardAction } from "./shared";

const INLINE_REPLIES = 2;

function mintOperationId() {
  return typeof crypto !== "undefined" && typeof crypto.randomUUID === "function"
    ? crypto.randomUUID()
    : `${Date.now()}-${Math.random().toString(16).slice(2)}`;
}

/** Re-reads the message, so the card and the model context show its real state. */
async function refresh(card: MessageCard) {
  bridge.showFollowUp(await bridge.callTool("read", { path: `messages/${card.messageId}` }));
}

/** "Got it" and an inline "Reply" composer that sends directly via MCP update. */
function Acknowledge({ card }: { card: MessageCard }) {
  const [replying, setReplying] = useState(false);
  const [draft, setDraft] = useState("");
  const pendingReplyOp = useRef<string | null>(null);
  const { run, busy, locked, exit, notice } = useCardAction(key => key === "reply" ? CARD_WORDS.replying : CARD_WORDS.gettingIt);

  const acknowledge = () => run("ack", async () => {
    const result = await bridge.callTool("update", { path: ackPath(card) });
    const outcome = ackOutcome(result);
    if (outcome.done || outcome.refresh) await refresh(card);
    return outcome;
  });

  const sendReply = (event: FormEvent) => {
    event.preventDefault();
    const trimmed = draft.trim();
    if (!trimmed || locked) return;
    void run("reply", async () => {
      const opId = pendingReplyOp.current ?? mintOperationId();
      pendingReplyOp.current = opId;
      const result = await bridge.callTool("update", { path: messageReplyPath(card, opId), body: trimmed });
      const outcome = ackOutcome(result);
      if (outcome.done || !outcome.retry) pendingReplyOp.current = null;
      if (outcome.done) {
        setDraft("");
        setReplying(false);
      }
      if (outcome.done || outcome.refresh) await refresh(card);
      return outcome;
    });
  };

  return <>
    {notice}
    {!exit && <Actions actions={[
      { label: CARD_WORDS.gotIt, busyLabel: CARD_WORDS.gettingIt, primary: true, busy: busy === "ack", disabled: locked, onClick: () => void acknowledge() },
      { label: CARD_WORDS.reply, disabled: locked, onClick: () => setReplying(open => !open) },
    ]} />}
    {!exit && replying && (
      <form className="flex items-center gap-2 min-w-0" onSubmit={sendReply} aria-label={CARD_WORDS.reply}>
        <Input
          type="text"
          className="flex-1 min-w-0"
          value={draft}
          onChange={event => setDraft(event.target.value)}
          placeholder={CARD_WORDS.replyPlaceholder}
          aria-label={CARD_WORDS.replyPlaceholder}
          disabled={locked}
        />
        <Button
          type="submit"
          variant="default"
          className="mcp-apps-primary"
          disabled={locked || !draft.trim()}
          aria-busy={busy === "reply" || undefined}
        >
          {busy === "reply" ? CARD_WORDS.replying : CARD_WORDS.sendReply}
        </Button>
      </form>
    )}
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
      {person.name} <StatusPill>{person.accessGiven ? CARD_WORDS.accessGiven : CARD_WORDS.recipientStates[person.state]}</StatusPill>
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
