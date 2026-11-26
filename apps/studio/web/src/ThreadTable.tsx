import { ChevronDown, ChevronRight, MessageCircle, UserRound } from "lucide-react";
import { useState, type ReactNode } from "react";
import { Button } from "@/components/ui/button";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import type { ThreadStatus } from "./thread-shapes";
import { PersonAvatar } from "./components/PersonAvatar";
import { StatusPill, type StatusTone } from "./components/StatusPill";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow, TableSortHead, TableTitle, TableTitleText } from "./components/ui/table";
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
      render={<button type="button" className="max-w-full rounded-full focus-visible:outline-2" />}>
      {row.activity ?? <StatusPill tone={TONES[row.statusKey ?? row.state ?? ""]}>{row.status}</StatusPill>}
    </PopoverTrigger>
    <PopoverContent side="bottom" align="start" className="w-48 gap-1 p-2" onClick={event => event.stopPropagation()}>
      <p className="px-1 pb-1 text-xs text-muted-foreground">Set the status by hand. It holds until the thread has new activity.</p>
      {MANUAL_STATUSES.map(([value, label]) => <Button key={value} type="button" size="xs" variant={value === row.statusKey ? "secondary" : "ghost"} className="justify-start" onClick={() => choose(value)}>{label}</Button>)}
      <Button type="button" size="xs" variant="ghost" className="justify-start" onClick={() => choose(null)}>Automatic</Button>
    </PopoverContent>
  </Popover>;
}

/* Column widths follow the table's own width (`@…/table`), so the title keeps the room beside the side nav or a pane:
   Detail narrows then hides, Owner becomes its avatar, and below 36rem each row stacks: the title, then status, detail
   and time. A column empty on every row is not shown. */
const COLUMN = {
  status: "w-36 @4xl/table:w-44",
  detail: "hidden w-36 @3xl/table:table-cell @4xl/table:w-40 @5xl/table:w-48 @6xl/table:w-56 @7xl/table:w-64",
  owner: "hidden w-12 @xl/table:table-cell @6xl/table:w-44",
  updated: "hidden w-24 @xl/table:table-cell",
  action: "w-36",
};

/** One sticky header for the thread list. A group is a foldable section row under it, not a second header. */
export function ThreadTable({ groups, sort, onSort, onOpen, onAction, onSetStatus, nudged }: {
  groups: ThreadTableGroup[]; sort: ThreadSort; onSort: (key: ThreadSort["key"]) => void; onOpen: (id: string) => void;
  /** A row's action button was pressed. */
  onAction?: (row: ThreadTableRow) => void;
  /** A member chose a status for a row by hand; `null` hands it back to the thread. */
  onSetStatus?: (row: ThreadTableRow, status: string | null) => void;
  /** Rows whose person this member nudged: their Nudge is done for the day. */
  nudged?: ReadonlySet<string>;
}) {
  const [folded, setFolded] = useState<Set<string>>(new Set());
  const [expanded, setExpanded] = useState<Set<string>>(new Set());
  const toggle = (set: Set<string>, label: string) => { const next = new Set(set); if (!next.delete(label)) next.add(label); return next; };
  const rows = groups.flatMap(group => group.rows);
  const hasDetail = rows.some(row => row.detail);
  const hasAction = Boolean(onAction) && rows.some(row => row.action);
  const columns = 4 + Number(hasDetail) + Number(hasAction);
  return <Table surface="plain" responsive="stacked" className="table-fixed" aria-label="Threads">
    <TableHeader>
      <TableRow>
        <TableSortHead direction={sort.key === "title" ? sort.direction : undefined} onSort={() => onSort("title")}>Title</TableSortHead>
        <TableSortHead className={COLUMN.status} direction={sort.key === "status" ? sort.direction : undefined} onSort={() => onSort("status")}>Status</TableSortHead>
        {hasDetail && <TableHead className={COLUMN.detail}>Detail</TableHead>}
        <TableSortHead className={COLUMN.owner} direction={sort.key === "creator" ? sort.direction : undefined} onSort={() => onSort("creator")}>
          <UserRound className="size-3.5 @6xl/table:hidden" aria-hidden="true" /><span className="@max-6xl/table:sr-only">Owner</span></TableSortHead>
        <TableSortHead className={COLUMN.updated} direction={sort.key === "updated" ? sort.direction : undefined} onSort={() => onSort("updated")}>Updated</TableSortHead>
        {hasAction && <TableHead className={COLUMN.action}><span className="sr-only">Action</span></TableHead>}
      </TableRow>
    </TableHeader>
    {groups.map(({ label, rows }) => {
      const isFolded = folded.has(label);
      const limit = COLLAPSED_ROWS[label];
      const shown = limit && !expanded.has(label) && rows.length > limit ? rows.slice(0, limit) : rows;
      return <TableBody key={label} aria-label={label ? `${label} threads` : undefined}
        className="thread-list-group [&>.list-row]:[content-visibility:auto] [&>.list-row]:[contain-intrinsic-size:auto_3.5rem]">
        {label && <tr className="@max-xl/table:block"><th colSpan={columns} scope="colgroup" className="px-2 pt-4 pb-2 text-left font-sans text-label font-medium tracking-wider text-muted-foreground uppercase @max-xl/table:block">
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
                <TableTitleText>{row.title}</TableTitleText>
              </TableTitle>
            </TableCell>
            <TableCell className="list-row-trailing">
              {onSetStatus && row.statusKey ? <StatusMenu row={row} onSetStatus={onSetStatus} /> : row.activity ?? <StatusPill tone={TONES[row.statusKey ?? row.state ?? ""]}>{row.status}</StatusPill>}
            </TableCell>
            {hasDetail && <TableCell className="hidden min-w-0 @3xl/table:table-cell @max-xl/table:block @max-xl/table:flex-1 @max-xl/table:empty:hidden">
              {row.detail ? <span className={row.action?.kind === "send_for_review" || (row.statusKey === "done") ? "block truncate text-warning-foreground" : "block truncate text-muted-foreground"} title={row.detail}>{row.detail}</span> : null}
            </TableCell>}
            <TableCell className="hidden min-w-0 @xl/table:table-cell">
              {row.creator ? <span className="flex min-w-0 items-center gap-2" title={row.creator}><PersonAvatar name={row.creator} size="sm" /><span className="truncate @max-6xl/table:sr-only">{row.creator}</span></span> : <span className="text-muted-foreground">Unknown</span>}
            </TableCell>
            <TableCell className="hidden whitespace-nowrap text-muted-foreground @xl/table:table-cell @max-xl/table:block @max-xl/table:empty:hidden">
              {updated.short && <time dateTime={row.updatedAt} title={updated.full}>{updated.short}</time>}
            </TableCell>
            {hasAction && <TableCell className="text-right @max-xl/table:empty:hidden">
              {row.action && onAction && (row.action.kind === "nudge" && nudged?.has(row.id)
                ? <Button size="xs" variant="outline" disabled title={`You nudged ${row.action.recipientName || "them"}. You can nudge again in 24 hours.`}>Nudged · just now</Button>
                : <Button size="xs" variant="outline" onClick={event => { event.stopPropagation(); onAction(row); }}>{ACTION_LABEL[row.action.kind]}</Button>)}
            </TableCell>}
          </TableRow>;
        })}
        {!isFolded && shown.length < rows.length && <tr className="@max-xl/table:block"><td colSpan={columns} className="px-2 py-2 @max-xl/table:block"><Button type="button" variant="ghost" size="xs" className="text-muted-foreground" onClick={() => setExpanded(toggle(expanded, label))}>Show all {rows.length}</Button></td></tr>}
      </TableBody>;
    })}
  </Table>;
}
