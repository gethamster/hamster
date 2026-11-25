import { BookOpen, FileText, GraduationCap, Scale, StickyNote } from "lucide-react";
import { cn } from "cn";
import { Card } from "./components/ui/card";
import { StatusPill, type StatusTone } from "./components/StatusPill";
import { Table, TableBody, TableCell, TableHeader, TableRow, TableSortHead, TableTitle } from "./components/ui/table";
import { displayTitle } from "./display-title.mjs";
import { knowledgeTypeLabel, standingLabel } from "./knowledge.mjs";
import type { Summary } from "./knowledge-types";
import { useMemo, useState, type ReactNode } from "react";

/** The type icon, in a box one body line tall so it sits on a title's first line. `knowledge-icon` is a test hook. */
export function KnowledgeIcon({ item, large = false }: { item: Summary; large?: boolean }) {
  const kind = item.type?.toLowerCase();
  const Icon = kind === "term" ? BookOpen : kind === "decision" ? Scale
    : kind === "note" ? StickyNote : kind === "lesson" ? GraduationCap : FileText;
  return <span title={knowledgeTypeLabel(item.type)} className={cn("knowledge-icon flex shrink-0 items-center justify-center text-muted-foreground", large ? "size-8" : "h-5 w-4")}>
    <Icon className={large ? "size-8" : "size-4"} strokeWidth={1.5} aria-hidden="true" />
  </span>;
}

/** Guidance in use reads as done, a proposal as waiting for a person, a historical record as ended. */
const STANDING_TONES: Record<string, StatusTone> = { accepted: "done", proposed: "waiting", historical: "ended" };
export function KnowledgeStanding({ item, showReference = false, label }: { item: Summary; showReference?: boolean; label?: string }) {
  if (item.standing === "reference" && !showReference) return null;
  return <span className="knowledge-standing flex justify-end" data-standing={item.standing}>
    <StatusPill tone={STANDING_TONES[item.standing ?? ""]}>{label ?? standingLabel(item.standing, item.status)}</StatusPill>
  </span>;
}

/** The knowledge library as names and status, with type conveyed by its icon. The `knowledge-*` classes are test hooks. */
export function KnowledgeList({ items, layout, selectedId, onOpen, onPrefetch, renderPreview }: {
  items: Summary[]; layout: "grid" | "table"; selectedId?: string | null;
  onOpen: (id: string) => void; onPrefetch: (id: string) => void;
  renderPreview?: (item: Summary) => ReactNode;
}) {
  const [sort, setSort] = useState<{ key: "title" | "standing"; direction: "asc" | "desc" } | null>(null);
  const sortBy = (key: "title" | "standing") => setSort(current => ({ key, direction: current?.key === key && current.direction === "asc" ? "desc" : "asc" }));
  const ordered = useMemo(() => !sort ? items : [...items].sort((left, right) => {
    const value = (item: Summary) => sort.key === "title" ? displayTitle(item) : item.standing === "reference" ? "" : standingLabel(item.standing, item.status);
    return (sort.direction === "asc" ? 1 : -1) * value(left).localeCompare(value(right));
  }), [items, sort]);
  const prefetch = (id: string) => ({ onFocus: () => onPrefetch(id), onPointerEnter: () => onPrefetch(id) });
  if (layout === "grid") return <ul className="knowledge-cards m-0 grid min-h-0 list-none grid-cols-[repeat(auto-fill,minmax(min(12rem,100%),1fr))] content-start gap-4 overflow-y-auto overscroll-contain p-1" aria-label="Knowledge items">
    {ordered.map(item => <li key={item.id} className="mx-auto w-full min-w-0 max-w-60 max-sm:max-w-none">
      <Card size="sm" className="knowledge-card relative aspect-4/5 gap-2 p-2 transition-colors hover:bg-hover-solid">
        <div className="flex min-w-0 items-center gap-2"><KnowledgeIcon item={item} /><span className="knowledge-card-title min-w-0 truncate text-sm font-medium">{displayTitle(item)}</span></div>
        <div className="knowledge-card-preview min-h-0 flex-1 overflow-hidden rounded-md bg-background">{renderPreview?.(item) ?? <div className="flex h-full items-center justify-center"><KnowledgeIcon item={item} large /></div>}</div>
        <button type="button" className="absolute inset-0 cursor-pointer rounded-xl focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring"
          data-document-id={item.id} aria-label={displayTitle(item)} title={displayTitle(item)} aria-current={item.id === selectedId ? "true" : undefined} onClick={() => onOpen(item.id)} {...prefetch(item.id)} />
      </Card>
    </li>)}
  </ul>;
  return <Table surface="plain" className="knowledge-table table-fixed" aria-label="Knowledge items">
    <TableHeader>
      <TableRow>
        <TableSortHead direction={sort?.key === "title" ? sort.direction : undefined} onSort={() => sortBy("title")}>Name</TableSortHead>
        <TableSortHead className="w-40 max-sm:w-36" direction={sort?.key === "standing" ? sort.direction : undefined} onSort={() => sortBy("standing")}>Status</TableSortHead>
      </TableRow>
    </TableHeader>
    <TableBody>{ordered.map(item => <TableRow key={item.id}>
      <TableCell>
        <TableTitle data-document-id={item.id} className="knowledge-table-title max-sm:h-auto max-sm:items-start" title={displayTitle(item)}
          onClick={() => onOpen(item.id)} {...prefetch(item.id)} aria-current={item.id === selectedId ? "true" : undefined}>
          <KnowledgeIcon item={item} />
          <span className="knowledge-title-content grid min-w-0 flex-1">
            <span className="truncate font-medium max-sm:line-clamp-2 max-sm:whitespace-normal">{displayTitle(item)}</span>
          </span>
        </TableTitle>
      </TableCell>
      <TableCell><KnowledgeStanding item={item} /></TableCell>
    </TableRow>)}</TableBody>
  </Table>;
}
