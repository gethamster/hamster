import { BookOpen, FileText, GraduationCap, Scale, StickyNote } from "lucide-react";
import { cn } from "cn";
import { StatusPill, type StatusTone } from "./components/StatusPill";
import { displayTitle } from "./display-title.mjs";
import { relativeTime } from "./chief-search.mjs";
import { knowledgeTypeLabel, listedDocuments, plainExcerpt, standingLabel } from "./knowledge.mjs";
import type { Summary } from "./knowledge-types";
import { useEffect, useRef } from "react";

/** The type icon, in a box one body line tall so it sits on a title's first line. `knowledge-icon` is a test hook. */
export function KnowledgeIcon({ item }: { item: Summary }) {
  const kind = item.type?.toLowerCase();
  const Icon = kind === "term" ? BookOpen : kind === "decision" ? Scale
    : kind === "note" ? StickyNote : kind === "lesson" ? GraduationCap : FileText;
  return <span title={knowledgeTypeLabel(item.type)} className="knowledge-icon flex h-5 w-4 shrink-0 items-center justify-center text-muted-foreground">
    <Icon className="size-4" strokeWidth={1.5} aria-hidden="true" />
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

/** The knowledge library as rows: type icon, the full title (it wraps, never truncates), a two-line excerpt, status
 * and when it last changed. The `knowledge-*` classes are test hooks. */
export function KnowledgeList({ items, selectedId, groupByType = false, showExcerpts = true, onOpen, onPrefetch }: {
  items: Summary[]; selectedId?: string | null; groupByType?: boolean; showExcerpts?: boolean;
  onOpen: (id: string) => void; onPrefetch: (id: string) => void;
}) {
  const list = useRef<HTMLUListElement>(null);
  // j and k move the selection; keep the chosen row on screen.
  useEffect(() => {
    if (selectedId) list.current?.querySelector(`[data-document-id="${CSS.escape(selectedId)}"]`)?.scrollIntoView({ block: "nearest" });
  }, [selectedId]);
  const prefetch = (id: string) => ({ onFocus: () => onPrefetch(id), onPointerEnter: () => onPrefetch(id) });
  return <ul ref={list} className="knowledge-table m-0 flex list-none flex-col p-0" aria-label="Knowledge items">
    {listedDocuments(items, groupByType).flatMap(group => [
      group.label && <li key={`group:${group.label}`} className="knowledge-group px-2 pb-1 pt-4 text-xs font-medium text-muted-foreground first:pt-1">{group.label}</li>,
      ...group.items.map(item => {
        const excerpt = showExcerpts ? plainExcerpt(item.snippet) : "";
        const updated = item.updatedAt ? relativeTime(item.updatedAt) : "";
        return <li key={item.id}>
          <button type="button" data-document-id={item.id} aria-labelledby={`knowledge-title-${item.id}`} aria-describedby={excerpt ? `knowledge-excerpt-${item.id}` : undefined} aria-current={item.id === selectedId ? "true" : undefined}
            className={cn("knowledge-table-title flex w-full cursor-pointer items-start gap-2 rounded-md px-2 py-2 text-left hover:bg-hover-solid focus-visible:bg-hover-solid focus-visible:outline-none aria-[current=true]:bg-hover-solid")}
            onClick={() => onOpen(item.id)} {...prefetch(item.id)}>
            <KnowledgeIcon item={item} />
            <span className="knowledge-title-content grid min-w-0 flex-1 gap-0.5">
              <span id={`knowledge-title-${item.id}`} className="knowledge-title wrap-anywhere font-medium" dir="auto">{displayTitle(item)}</span>
              {excerpt && <span id={`knowledge-excerpt-${item.id}`} className="knowledge-excerpt line-clamp-2 wrap-anywhere text-sm text-muted-foreground" dir="auto">{excerpt}</span>}
            </span>
            <span className="flex shrink-0 flex-col items-end gap-1 text-xs text-muted-foreground">
              <KnowledgeStanding item={item} />
              {updated && <span className="knowledge-updated" title={item.updatedAt ?? undefined}>{updated}</span>}
            </span>
          </button>
        </li>;
      }),
    ])}
  </ul>;
}
