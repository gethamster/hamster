import type { ReactNode } from "react";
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

/** The thread's name, then where it stands: the state pill and the attention line. */
function ThreadHeading({ card, trailing }: { card: ThreadCard; trailing?: ReactNode }) {
  return <div className="mcp-apps-stack-tight">
    <Heading title={card.title} trailing={trailing} />
    <p className="mcp-apps-status"><StatusPill>{card.state}</StatusPill>{card.stage && <span>{card.stage}</span>}</p>
  </div>;
}

/** A delivered thread's Before | After, as the tool result carried it. */
function Shots({ card }: { card: ThreadCard }) {
  return card.image ? <img className="mcp-apps-shots" src={card.image} alt="Before and after screenshots of the delivered change" /> : null;
}

/** Where the delivered work lives outside Studio: its preview while it opens (first), then its pull request. */
function deliveredActions(card: ThreadCard): [preview: Action | false, pullRequest: Action | false] {
  const link = (url: string, label: string, primary = false): Action | false => !!url && { label, primary, onClick: () => void bridge.open(url) };
  return [link(card.previewUrl, "Open preview", true), link(card.pullRequestUrl, "Open pull request")];
}

export function Thread({ card, full }: { card: ThreadCard; full: boolean }) {
  if (full) return <CardFrame full studioUrl={card.studioUrl}>
    <ThreadHeading card={card} />
    {card.waiting && <p className="mcp-apps-prose" dir="auto">{card.waiting}</p>}
    {card.progress && <Section label="Progress"><p className="mcp-apps-prose" dir="auto">{card.progress}</p></Section>}
    {card.image && <Section label="Before | After"><Shots card={card} /></Section>}
    <Actions actions={deliveredActions(card)} />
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
  </CardFrame>;
  const [first] = card.openQuestions;
  const [preview, pullRequest] = deliveredActions(card);
  return <CardFrame full={false}>
    <ThreadHeading card={card} trailing={<ExpandButton />} />
    {card.waiting && <p className="mcp-apps-prose" dir="auto">{card.waiting}</p>}
    {first && first.question !== card.waiting && <p className="mcp-apps-prose" dir="auto">{first.question}</p>}
    {(card.openQuestions.length > 0 || card.latestDelivery) && <p className="mcp-apps-muted">
      {[
        card.openQuestions.length > 0 && `${card.openQuestions.length} open ${card.openQuestions.length === 1 ? "question" : "questions"}`,
        card.latestDelivery && `${deliveryTitle(card.latestDelivery)}: ${deliveryLabel(card.latestDelivery).toLowerCase()}`,
      ].filter(Boolean).join(" · ")}
    </p>}
    <Shots card={card} />
    {/* Two actions inline: an open preview takes Studio's place where Expand still offers Studio; otherwise Studio stays. */}
    <Actions actions={bridge.canExpand() && preview ? [preview, pullRequest] : [studioAction(card.studioUrl), preview ? { ...preview, primary: false } : pullRequest]} />
  </CardFrame>;
}

export function Threads({ card, full }: { card: ThreadsCard; full: boolean }) {
  const { limit, action } = useRowLimit(card.threads.length);
  return <CardFrame full={full} studioUrl={card.studioUrl}>
    {card.threads.length ? <ThreadRows card={card} limit={full ? card.threads.length : limit} /> : <Empty message="No delivery threads yet." />}
    {!full && <Actions actions={[studioAction(card.studioUrl), action]} />}
  </CardFrame>;
}
