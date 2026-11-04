import { useId, useState, useSyncExternalStore, type ReactNode } from "react";
import { FileCheck2, FileClock, FileText, FileX2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { EmptyList } from "@/components/EmptyList";
import { ListRow } from "@/components/ListRow";
import { StatusPill } from "@/components/StatusPill";
import { standingLabel } from "../../knowledge.mjs";
import { INLINE_ROWS, MORE_ROWS, type DecisionRow, type ErrorCard } from "../../mcp-apps-cards.mjs";
import { bridge } from "../bridge";

export type Action = { label: string; onClick: () => void; primary?: boolean; disabled?: boolean };

/** The card's actions, at most two, primary first. */
export function Actions({ actions }: { actions: (Action | false | "" | null | undefined)[] }) {
  const shown = actions.filter((action): action is Action => !!action).slice(0, 2);
  if (!shown.length) return null;
  return <div className="mcp-apps-actions" data-actions>
    {shown.map(action => <Button key={action.label} variant={action.primary ? "default" : "outline"} disabled={action.disabled} onClick={action.onClick}>{action.label}</Button>)}
  </div>;
}

/** The card's Studio page as its primary action. */
export function studioAction(url: string, label = "Open in Studio"): Action | false {
  return !!url && { label, primary: true, onClick: () => void bridge.open(url) };
}

/** A proposal is reviewed in Studio, where people accept or reject it; anything else is opened there. */
export function studioLabel(standing: string) {
  return standing === "proposed" ? "Review in Studio" : "Open in Studio";
}

/** Opens the card fullscreen, when the host offers it. */
export function expandAction(label = "Expand", then?: () => void): Action | false {
  return bridge.canExpand() && { label, onClick: () => void bridge.expand().then(then) };
}

/** A card's title with its status beside it. */
export function Heading({ title, pill, as: Tag = "h2" }: { title: string; pill?: ReactNode; as?: "h1" | "h2" }) {
  return <div className="mcp-apps-heading">
    <Tag className="mcp-apps-title" dir="auto">{title}</Tag>
    {pill && <StatusPill>{pill}</StatusPill>}
  </div>;
}

export function Section({ label, children }: { label: string; children: ReactNode }) {
  const id = useId();
  return <section className="mcp-apps-section" aria-labelledby={id}>
    <h3 id={id} className="mcp-apps-label">{label}</h3>
    {children}
  </section>;
}

export function Rows({ children }: { children: ReactNode }) {
  return <div className="mcp-apps-rows">{children}</div>;
}

const STANDING_ICONS: Record<string, ReactNode> = {
  accepted: <FileCheck2 size={16} />,
  proposed: <FileClock size={16} />,
  historical: <FileX2 size={16} />,
};

export function DecisionListRow({ decision, onOpen }: { decision: DecisionRow; onOpen?: (decision: DecisionRow) => void }) {
  return <ListRow
    icon={STANDING_ICONS[decision.standing] ?? <FileText size={16} />}
    title={decision.title}
    subtitle={[decision.typeLabel, decision.snippet].filter(Boolean).join(" · ") || undefined}
    trailing={<StatusPill>{standingLabel(decision.standing)}</StatusPill>}
    onClick={() => onOpen ? onOpen(decision) : void bridge.open(decision.studioUrl)}
  />;
}

export function Empty({ message }: { message: string }) {
  return <EmptyList message={message} />;
}

export function ErrorState({ card }: { card: ErrorCard }) {
  return <EmptyList role="alert" message={card.hint ? `${card.message} ${card.hint}` : card.message} />;
}

/** Every card's frame. Inline: a padded card. Fullscreen: the title and the Studio link on top, one scroll column under it.
 * A host request that failed shows on top of either. */
export function CardFrame({ full, studioUrl, studioLabel = "Open in Studio", children }: { full: boolean; studioUrl?: string; studioLabel?: string; children: ReactNode }) {
  const { failure } = useSyncExternalStore(bridge.subscribe, bridge.getState);
  const title = bridge.title();
  const notice = failure && <ErrorState card={{ kind: "error", code: "host", message: failure, hint: "" }} />;
  if (!full) return <div className="mcp-apps-card">{notice}{children}</div>;
  return <div className="mcp-apps-full">
    <header className="mcp-apps-topbar">
      {title && <h1 className="mcp-apps-topbar-title" dir="auto">{title}</h1>}
      {studioUrl && <Button variant="outline" onClick={() => void bridge.open(studioUrl)}>{studioLabel}</Button>}
    </header>
    {notice}
    {children}
  </div>;
}

/** Inline lists show three rows, then eight with Show more. `showAll` offers fullscreen instead, when the host has it. */
export function useRowLimit(count: number, showAll = false) {
  const [more, setMore] = useState(false);
  const limit = more ? MORE_ROWS : INLINE_ROWS;
  const action = count > limit && ((showAll && expandAction("Show all")) || (!more && { label: "Show more", onClick: () => setMore(true) }));
  return { limit, action };
}

export function Skeleton({ lines = 2 }: { lines?: number }) {
  return <div className="mcp-apps-skeleton" aria-hidden>
    {Array.from({ length: lines }, (_, index) => <span key={index} />)}
  </div>;
}
