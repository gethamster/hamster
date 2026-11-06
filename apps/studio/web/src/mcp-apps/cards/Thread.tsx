import { MessageCircleQuestion, Network, Truck } from "lucide-react";
import { ListRow } from "@/components/ListRow";
import { StatusPill } from "@/components/StatusPill";
import { type ThreadCard, type ThreadDelivery, type ThreadsCard } from "../../mcp-apps-cards.mjs";
import { bridge } from "../bridge";
import { Actions, CardFrame, Empty, ExpandButton, Heading, Rows, Section, studioAction, useRowLimit, type Action } from "./shared";

const DELIVERY_LABELS: Record<string, string> = { queued: "Queued", delivered: "Delivered", blocked: "Blocked", exhausted: "Failed", withdrawn: "Withdrawn" };

function deliveryLabel(delivery: ThreadDelivery) {
  return DELIVERY_LABELS[delivery.state] ?? "Pending";
}

function deliveryTitle(delivery: ThreadDelivery) {
  return delivery.sequence === null ? "Delivery" : `Delivery ${delivery.sequence}`;
}

export function ThreadRows({ card, limit }: { card: ThreadsCard; limit: number }) {
  return <Rows>{card.threads.slice(0, limit).map(thread => <ListRow key={thread.id} icon={<Network size={16} />} title={thread.title} subtitle={thread.stage || undefined}
    trailing={thread.state ? <StatusPill>{thread.state}</StatusPill> : undefined} onClick={() => void bridge.open(thread.studioUrl)} />)}</Rows>;
}

/** Where the delivered work lives outside Studio, its pull request first: the first is the card's one primary action. */
function deliveredActions(card: ThreadCard): Action[] {
  return ([[card.pullRequestUrl, "Open pull request"], [card.previewUrl, "Open preview"]] as const)
    .filter(([url]) => url)
    .map(([url, label], index) => ({ label, primary: index === 0, onClick: () => void bridge.open(url) }));
}

/** The muted meta line: the stage when it says more than the pill, open questions, and a delivery that hasn't landed. */
function meta(card: ThreadCard) {
  const questions = card.openQuestions.length;
  const delivery = card.latestDelivery && card.latestDelivery.state !== "delivered" ? card.latestDelivery : null;
  return [
    card.stage,
    questions > 0 && `${questions} open ${questions === 1 ? "question" : "questions"}`,
    delivery && `${deliveryTitle(delivery)}: ${deliveryLabel(delivery).toLowerCase()}`,
  ].filter(Boolean).join(" · ");
}

/** The thread card, the decision card's anatomy: title and status pill on one row, a muted meta line, then at most two
 * actions. A delivered thread's actions are its pull request and preview, and its title opens Studio; otherwise Open
 * in Studio. The walkthrough's images go to the assistant, not into the card. */
export function Thread({ card, full }: { card: ThreadCard; full: boolean }) {
  const delivered = deliveredActions(card);
  const line = meta(card);
  if (full) return <CardFrame full studioUrl={card.studioUrl}>
    <Heading title={card.title} pill={card.state} />
    {line && <p className="mcp-apps-muted">{line}</p>}
    {card.waiting && <p className="mcp-apps-prose" dir="auto">{card.waiting}</p>}
    {card.progress && <Section label="Progress"><p className="mcp-apps-prose" dir="auto">{card.progress}</p></Section>}
    <Section label="Questions">
      {card.questions.length ? <Rows>{card.questions.map(question => <ListRow key={question.id} icon={<MessageCircleQuestion size={16} />} title={question.question}
        subtitle={question.answer || undefined} trailing={<StatusPill>{question.answer ? "Answered" : "Open"}</StatusPill>} />)}</Rows>
        : <p className="mcp-apps-muted">No questions.</p>}
      {card.openQuestions.length > 0 && <p className="mcp-apps-muted">To answer a question, reply in this chat.</p>}
    </Section>
    <Section label="Deliveries">
      {card.deliveries.length ? <Rows>{card.deliveries.map(delivery => <ListRow key={delivery.id} icon={<Truck size={16} />} title={deliveryTitle(delivery)}
        subtitle={delivery.problem || undefined} trailing={<StatusPill>{deliveryLabel(delivery)}</StatusPill>} />)}</Rows>
        : <p className="mcp-apps-muted">No deliveries yet.</p>}
    </Section>
    <Actions actions={delivered} />
  </CardFrame>;
  const [first] = card.openQuestions;
  return <CardFrame full={false}>
    <Heading title={card.title} pill={card.state} href={delivered.length ? card.studioUrl || undefined : undefined} trailing={<ExpandButton />} />
    {card.waiting && <p className="mcp-apps-prose" dir="auto">{card.waiting}</p>}
    {first && first.question !== card.waiting && <p className="mcp-apps-prose" dir="auto">{first.question}</p>}
    {line && <p className="mcp-apps-muted">{line}</p>}
    <Actions actions={delivered.length ? delivered : [studioAction(card.studioUrl)]} />
  </CardFrame>;
}

export function Threads({ card, full }: { card: ThreadsCard; full: boolean }) {
  const { limit, action } = useRowLimit(card.threads.length);
  return <CardFrame full={full} studioUrl={card.studioUrl}>
    {card.threads.length ? <ThreadRows card={card} limit={full ? card.threads.length : limit} /> : <Empty message="No delivery threads yet." />}
    {!full && <Actions actions={[studioAction(card.studioUrl), action]} />}
  </CardFrame>;
}
