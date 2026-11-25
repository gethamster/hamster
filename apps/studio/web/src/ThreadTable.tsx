import { ChevronDown, ChevronRight, MessageCircle } from "lucide-react";
import { useState, type ReactNode } from "react";
import { Button } from "@/components/ui/button";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import type { ThreadStatus } from "./thread-shapes";
import { PersonAvatar } from "./components/PersonAvatar";
import { StatusPill, type StatusTone } from "./components/StatusPill";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow, TableSortHead, TableTitle } from "./components/ui/table";
import { formatUpdated } from "./threads.mjs";

export type ThreadSort = { key: "title" | "status" | "creator" | "updated"; direction: "asc" | "desc" };
export type ThreadTableRow = {
  id: string; title: string; status: string; state?: string; creator?: string | null; updatedAt?: string;
  /** The live activity label, which replaces the plain status words. */
  activity?: ReactNode;
  /** The status's key, its reason line and the action the row offers (`team_work/status.rs`). */
  statusKey?: string; detail?: string; action?: ThreadStatus["action"];
};

const TONES: Record<string, StatusTone> = { needs_you: "waiting", waiting: "waiting", failed: "attention", idle: "attention", done: "done", stopped: "ended" };
/** A group of this many rows or more shows only its latest few until "Show all". */
const COLLAPSED_ROWS: Record<string, number> = { Done: 5 };
const ACTION_LABEL: Record<string, string> = { nudge: "Nudge", send_for_review: "Send for review" };

export type ThreadTableGroup = { label: string; rows: ThreadTableRow[] };

const MANUAL_STATUSES: [string, string][] = [["in_progress", "In progress"], ["idle", "Idle"], ["done", "Done"], ["stopped", "Stopped"]];

/** The status pill; pressing it lets a member who can act on the thread set the status by hand. */
function StatusMenu({ row, onSetStatus }: { row: ThreadTableRow; onSetStatus: (row: ThreadTableRow, status: string | null) => void }) {
  const [open, setOpen] = useState(false);
  const choose = (status: string | null) => { setOpen(false); onSetStatus(row, status); };
  return <Popover open={open} onOpenChange={setOpen}>
    <PopoverTrigger aria-label={`Status of ${row.title}: ${row.status}. Change it`} onClick={event => event.stopPropagation()}
      render={<button type="button" className="rounded-full focus-visible:outline-2" />}>
      {row.activity ?? <StatusPill tone={TONES[row.statusKey ?? row.state ?? ""]}>{row.status}</StatusPill>}
    </PopoverTrigger>
    <PopoverContent side="bottom" align="start" className="w-48 gap-1 p-2" onClick={event => event.stopPropagation()}>
      <p className="px-1 pb-1 text-xs text-muted-foreground">Set the status by hand. It holds until the thread has new activity.</p>
      {MANUAL_STATUSES.map(([value, label]) => <Button key={value} type="button" size="xs" variant={value === row.statusKey ? "secondary" : "ghost"} className="justify-start" onClick={() => choose(value)}>{label}</Button>)}
      <Button type="button" size="xs" variant="ghost" className="justify-start" onClick={() => choose(null)}>Automatic</Button>
    </PopoverContent>
  </Popover>;
}

/** One sticky header for the thread list. A group is a foldable section row under it, not a second header. */
export function ThreadTable({ groups, sort, onSort, onOpen, onAction, onSetStatus }: {
  groups: ThreadTableGroup[]; sort: ThreadSort; onSort: (key: ThreadSort["key"]) => void; onOpen: (id: string) => void;
  /** A row's action button was pressed. */
  onAction?: (row: ThreadTableRow) => void;
  /** A member chose a status for a row by hand; `null` hands it back to the thread. */
  onSetStatus?: (row: ThreadTableRow, status: string | null) => void;
}) {
  const [folded, setFolded] = useState<Set<string>>(new Set());
  const [expanded, setExpanded] = useState<Set<string>>(new Set());
  const toggle = (set: Set<string>, label: string) => { const next = new Set(set); if (!next.delete(label)) next.add(label); return next; };
  return <Table surface="plain" className="table-fixed" aria-label="Threads">
    <TableHeader>
      <TableRow>
        <TableSortHead direction={sort.key === "title" ? sort.direction : undefined} onSort={() => onSort("title")}><span className="md:hidden">Name</span><span className="hidden md:inline">Title</span></TableSortHead>
        <TableSortHead className="w-48 max-sm:w-36 max-md:text-right" direction={sort.key === "status" ? sort.direction : undefined} onSort={() => onSort("status")}>Status</TableSortHead>
        <TableHead className="hidden w-64 lg:table-cell">Detail</TableHead>
        <TableSortHead className="hidden w-44 md:table-cell" direction={sort.key === "creator" ? sort.direction : undefined} onSort={() => onSort("creator")}>Owner</TableSortHead>
        <TableSortHead className="hidden w-28 md:table-cell" direction={sort.key === "updated" ? sort.direction : undefined} onSort={() => onSort("updated")}>Updated</TableSortHead>
        <TableHead className="w-36 max-sm:w-28"><span className="sr-only">Action</span></TableHead>
      </TableRow>
    </TableHeader>
    {groups.map(({ label, rows }) => {
      const isFolded = folded.has(label);
      const limit = COLLAPSED_ROWS[label];
      const shown = limit && !expanded.has(label) && rows.length > limit ? rows.slice(0, limit) : rows;
      return <TableBody key={label} aria-label={label ? `${label} threads` : undefined}
        className="thread-list-group [&>.list-row]:[content-visibility:auto] [&>.list-row]:[contain-intrinsic-size:auto_3.5rem]">
        {label && <tr><th colSpan={6} scope="colgroup" className="px-2 pt-4 pb-2 text-left font-sans text-label font-medium tracking-wider text-muted-foreground uppercase">
          <Button type="button" variant="ghost" size="xs" className="uppercase" aria-expanded={!isFolded} onClick={() => setFolded(toggle(folded, label))}>
            {isFolded ? <ChevronRight size={14} aria-hidden="true" /> : <ChevronDown size={14} aria-hidden="true" />}{label}<span className="font-normal">{rows.length}</span>
          </Button>
        </th></tr>}
        {!isFolded && shown.map(row => {
          const updated = formatUpdated(row.updatedAt);
          return <TableRow key={row.id} className="list-row cursor-pointer" onClick={() => onOpen(row.id)}>
            <TableCell className="min-w-0">
              <TableTitle className="list-row-title" title={row.title} dir="auto" onClick={() => onOpen(row.id)}>
                <MessageCircle size={16} className="shrink-0 text-muted-foreground" aria-hidden="true" />
                <span className="min-w-0 truncate">{row.title}</span>
              </TableTitle>
            </TableCell>
            <TableCell className="list-row-trailing max-md:text-right">
              {onSetStatus && row.statusKey ? <StatusMenu row={row} onSetStatus={onSetStatus} /> : row.activity ?? <StatusPill tone={TONES[row.statusKey ?? row.state ?? ""]}>{row.status}</StatusPill>}
            </TableCell>
            <TableCell className="hidden min-w-0 lg:table-cell">
              {row.detail ? <span className={row.action?.kind === "send_for_review" || (row.statusKey === "done") ? "block truncate text-warning-foreground" : "block truncate text-muted-foreground"} title={row.detail}>{row.detail}</span> : null}
            </TableCell>
            <TableCell className="hidden min-w-0 md:table-cell">
              {row.creator ? <span className="flex min-w-0 items-center gap-2" title={row.creator}><PersonAvatar name={row.creator} size="sm" /><span className="truncate">{row.creator}</span></span> : <span className="text-muted-foreground">Unknown</span>}
            </TableCell>
            <TableCell className="hidden whitespace-nowrap text-muted-foreground md:table-cell">
              <time dateTime={row.updatedAt} title={updated.full}>{updated.short}</time>
            </TableCell>
            <TableCell className="text-right">
              {row.action && onAction && <Button size="xs" variant="outline" onClick={event => { event.stopPropagation(); onAction(row); }}>{ACTION_LABEL[row.action.kind]}</Button>}
            </TableCell>
          </TableRow>;
        })}
        {!isFolded && shown.length < rows.length && <tr><td colSpan={6} className="px-2 py-2"><Button type="button" variant="ghost" size="xs" className="text-muted-foreground" onClick={() => setExpanded(toggle(expanded, label))}>Show all {rows.length}</Button></td></tr>}
      </TableBody>;
    })}
  </Table>;
}
