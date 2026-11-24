import { BookOpen, FileCheck2, FilePenLine, FileText } from "lucide-react";
import { cn } from "cn";
import { Card } from "./components/ui/card";
import { StatusPill, type StatusTone } from "./components/StatusPill";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "./components/ui/table";
import { displayTitle } from "./display-title.mjs";
import { knowledgeTypeLabel, standingLabel } from "./knowledge.mjs";
import type { Summary } from "./knowledge-types";

/** The type icon, in a box one body line tall so it sits on a title's first line. `knowledge-icon` is a test hook. */
export function KnowledgeIcon({ item }: { item: Summary }) {
  const Icon = item.type?.toLowerCase() === "term" ? BookOpen
    : item.standing === "accepted" ? FileCheck2 : item.standing === "proposed" ? FilePenLine : FileText;
  return <span className="knowledge-icon flex h-5 w-4 shrink-0 items-center justify-center text-muted-foreground">
    <Icon className="size-4" strokeWidth={1.5} aria-hidden="true" />
  </span>;
}

/** Guidance in use reads as done, a proposal as waiting for a person, a historical record as ended. */
const STANDING_TONES: Record<string, StatusTone> = { accepted: "done", proposed: "waiting", historical: "ended" };
export function KnowledgeStanding({ item }: { item: Summary }) {
  return <span className="knowledge-standing flex" data-standing={item.standing}>
    <StatusPill tone={STANDING_TONES[item.standing ?? ""]}>{standingLabel(item.standing)}</StatusPill>
  </span>;
}

const summaryClass = "knowledge-summary text-xs font-normal text-muted-foreground wrap-anywhere";

/** The knowledge library as a table (Name, Type, Status) or as a grid of cards. The table scrolls inside its own area
 * under a sticky header; below sm its Type column is left out. The `knowledge-*` classes are test hooks. */
export function KnowledgeList({ items, layout, selectedId, onOpen, onPrefetch }: {
  items: Summary[]; layout: "grid" | "table"; selectedId?: string | null;
  onOpen: (id: string) => void; onPrefetch: (id: string) => void;
}) {
  const prefetch = (id: string) => ({ onFocus: () => onPrefetch(id), onPointerEnter: () => onPrefetch(id) });
  if (layout === "grid") return <ul className="knowledge-cards m-0 grid min-h-0 list-none grid-cols-[repeat(auto-fill,minmax(min(15rem,100%),1fr))] gap-3 overflow-y-auto overscroll-contain p-0 pb-1" aria-label="Knowledge items">
    {items.map(item => <li key={item.id} className="min-w-0">
      <button type="button" className="group/card-button block h-full w-full cursor-pointer rounded-xl text-left focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring"
        aria-pressed={item.id === selectedId} onClick={() => onOpen(item.id)} {...prefetch(item.id)}>
        <Card size="sm" className={cn("knowledge-card h-full min-h-40 gap-2 px-4 transition-colors group-hover/card-button:bg-hover-solid",
          item.id === selectedId && "bg-surface-selected ring-stroke-hover group-hover/card-button:bg-surface-selected")}>
          <span className="flex items-center gap-2 text-xs text-muted-foreground"><KnowledgeIcon item={item} />{knowledgeTypeLabel(item.type)}</span>
          <span className="knowledge-card-title font-medium wrap-anywhere">{displayTitle(item)}</span>
          {item.snippet && <span className={cn(summaryClass, "line-clamp-3")}>{item.snippet}</span>}
          <span className="mt-auto pt-1"><KnowledgeStanding item={item} /></span>
        </Card>
      </button>
    </li>)}
  </ul>;
  return <Table surface="plain" className="knowledge-table table-fixed border-separate border-spacing-0 [&_td]:border-b [&_th]:border-b [&_tr:last-child>td]:border-b-0 [&_td:first-child]:pl-0 [&_th:first-child]:pl-0 [&_td:last-child]:pr-0 [&_th:last-child]:pr-0" aria-label="Knowledge items">
    <TableHeader className="sticky top-0 z-10 bg-surface-panel">
      <TableRow>
        <TableHead>Name</TableHead>
        <TableHead className="w-32 max-sm:hidden">Type</TableHead>
        <TableHead className="w-40 max-sm:w-28">Status</TableHead>
      </TableRow>
    </TableHeader>
    <TableBody>{items.map(item => <TableRow key={item.id} data-state={item.id === selectedId ? "selected" : undefined}>
      <TableCell className="py-3 align-top whitespace-normal">
        <button type="button" className="knowledge-table-title flex w-full min-w-0 cursor-pointer items-start gap-3 rounded-sm text-left focus-visible:outline-2 focus-visible:outline-ring"
          onClick={() => onOpen(item.id)} {...prefetch(item.id)} aria-current={item.id === selectedId ? "true" : undefined}>
          <KnowledgeIcon item={item} />
          <span className="knowledge-title-content grid min-w-0 flex-1 gap-0.5">
            <span className="font-medium wrap-anywhere">{displayTitle(item)}</span>
            {item.snippet && <span className={cn(summaryClass, "line-clamp-2")}>{item.snippet}</span>}
          </span>
        </button>
      </TableCell>
      <TableCell className="py-3 align-top text-xs leading-5 whitespace-normal text-muted-foreground wrap-anywhere max-sm:hidden">{knowledgeTypeLabel(item.type)}</TableCell>
      <TableCell className="py-3 align-top"><KnowledgeStanding item={item} /></TableCell>
    </TableRow>)}</TableBody>
  </Table>;
}
