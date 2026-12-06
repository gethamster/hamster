import { ChevronDown, ChevronRight, UserRound } from "lucide-react";
import { useRef, useState, type ReactNode } from "react";
import { Button } from "@/components/ui/button";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import type { ThreadCommand } from "./api";
import { ThreadClosure } from "./ThreadClosure";
import type { ThreadStatus } from "./thread-shapes";
import { PersonAvatar } from "./components/PersonAvatar";
import { StatusPill, type StatusTone } from "./components/StatusPill";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow, TableSortHead, TableTitle, TableTitleText } from "./components/ui/table";
import { formatUpdated } from "./threads.mjs";
import { useVirtualWindow } from "./hooks/useVirtualWindow";
import { useHoverPrefetch } from "./hooks/useHoverPrefetch";

export type ThreadSort = { key: "title" | "status" | "creator" | "updated"; direction: "asc" | "desc" };
export type ThreadTableRow = {
  id: string; title: string; status: string; state?: string; creator?: string | null; updatedAt?: string;
  /** The live activity label, which replaces the plain status words. */
  activity?: ReactNode;
  /** The status's key, its reason line and the action the row offers (`team_work/status.rs`). */
  statusKey?: string; detail?: string; action?: ThreadStatus["action"];
  /** The full waiting-on names and context, available on hover and focus. */
  statusContext?: string;
  /** The viewer may Close or Reopen this thread. */
  canClose?: boolean;
  projectId?: string | null;
};

const TONES: Record<string, StatusTone> = { needs_you: "waiting", waiting: "waiting", failed: "attention", idle: "attention", done: "done", closed: "ended", stopped: "ended" };
/** A group of this many rows or more shows only its latest few until "Show all". */
const COLLAPSED_ROWS: Record<string, number> = { Done: 5 };
const ACTION_LABEL: Record<string, string> = { nudge: "Nudge", send_for_review: "Send for review" };

export type ThreadTableGroup = { label: string; rows: ThreadTableRow[] };

/* Column widths follow the table's own width (`@…/table`), so the title keeps the room beside the side nav or a pane:
   Detail narrows then hides, Owner becomes its avatar, and below 36rem each row stacks: the title, then status, detail
   and time. A column empty on every row is not shown. */
const COLUMN = {
  status: "w-36 @4xl/table:w-44",
  detail: "hidden w-36 @3xl/table:table-cell @4xl/table:w-40 @5xl/table:w-48 @6xl/table:w-56 @7xl/table:w-64",
  owner: "hidden w-12 @xl/table:table-cell",
  updated: "hidden w-24 @xl/table:table-cell",
  action: "w-36",
  /** Nudge or Send for review, beside Close thread or Reopen thread. */
  actionWithClosure: "w-56",
};

/** One sticky header for the thread list. A group is a foldable section row under it, not a second header. */
export function ThreadTable({ groups, sort, onSort, onOpen, onPrefetch, onAction, nudged, orgId, command, onClosed }: {
  groups: ThreadTableGroup[]; sort: ThreadSort; onSort: (key: ThreadSort["key"]) => void; onOpen: (id: string) => void;
  /** Debounced hover/focus prefetch for a row's thread detail + chunk. */
  onPrefetch?: (id: string) => void;
  /** A row's action button was pressed. */
  onAction?: (row: ThreadTableRow) => void;
  /** Rows whose person this member nudged: their Nudge is done for the day. */
  nudged?: ReadonlySet<string>;
  /** Close and Reopen, with the shared dialog, for a row whose viewer may. The server checks again. */
  orgId?: string;
  command?: (id: string) => ThreadCommand;
  onClosed?: () => void;
}) {
  const prefetch = useHoverPrefetch();
  const [folded, setFolded] = useState<Set<string>>(new Set());
  const [expanded, setExpanded] = useState<Set<string>>(new Set());
  const toggle = (set: Set<string>, label: string) => { const next = new Set(set); if (!next.delete(label)) next.add(label); return next; };
  const rows = groups.flatMap(group => group.rows);
  const hasDetail = rows.some(row => row.detail);
  const hasClosure = Boolean(command) && rows.some(row => row.canClose && row.statusKey);
  const hasAction = (Boolean(onAction) && rows.some(row => row.action)) || hasClosure;
  const columns = 4 + Number(hasDetail) + Number(hasAction);
  return <Table surface="plain" responsive="stacked" className="table-fixed" aria-label="Threads">
    <TableHeader>
      <TableRow>
        <TableSortHead direction={sort.key === "title" ? sort.direction : undefined} onSort={() => onSort("title")}>Title</TableSortHead>
        <TableSortHead className={COLUMN.status} direction={sort.key === "status" ? sort.direction : undefined} onSort={() => onSort("status")}>Status</TableSortHead>
        {hasDetail && <TableHead className={COLUMN.detail}>Detail</TableHead>}
        <TableSortHead className={COLUMN.owner} direction={sort.key === "creator" ? sort.direction : undefined} onSort={() => onSort("creator")}>
          <UserRound className="size-3.5" aria-hidden="true" /><span className="sr-only">Owner</span></TableSortHead>
        <TableSortHead className={COLUMN.updated} direction={sort.key === "updated" ? sort.direction : undefined} onSort={() => onSort("updated")}>Updated</TableSortHead>
        {hasAction && <TableHead className={hasClosure ? COLUMN.actionWithClosure : COLUMN.action}><span className="sr-only">Action</span></TableHead>}
      </TableRow>
    </TableHeader>
    {groups.map(({ label, rows }) => (
      <ThreadTableGroupBody
        key={label}
        label={label}
        rows={rows}
        columns={columns}
        hasDetail={hasDetail}
        hasClosure={hasClosure}
        hasAction={hasAction}
        isFolded={folded.has(label)}
        isExpanded={expanded.has(label)}
        onToggleFold={() => setFolded(toggle(folded, label))}
        onToggleExpand={() => setExpanded(toggle(expanded, label))}
        onOpen={id => { prefetch.cancel(id); onOpen(id); }}
        onPrefetchEnter={onPrefetch ? id => prefetch.schedule(id, () => onPrefetch(id)) : undefined}
        onPrefetchLeave={onPrefetch ? id => prefetch.cancel(id) : undefined}
        onAction={onAction}
        nudged={nudged}
        orgId={orgId}
        command={command}
        onClosed={onClosed}
      />
    ))}
  </Table>;
}

const THREAD_TABLE_VIRTUAL_THRESHOLD = 50;
const THREAD_TABLE_ROW_HEIGHT = 56;

function ThreadTableGroupBody({
  label, rows, columns, hasDetail, hasClosure, hasAction, isFolded, isExpanded,
  onToggleFold, onToggleExpand, onOpen, onPrefetchEnter, onPrefetchLeave, onAction, nudged, orgId, command, onClosed,
}: {
  label: string;
  rows: ThreadTableRow[];
  columns: number;
  hasDetail: boolean;
  hasClosure: boolean;
  hasAction: boolean;
  isFolded: boolean;
  isExpanded: boolean;
  onToggleFold: () => void;
  onToggleExpand: () => void;
  onOpen: (id: string) => void;
  onPrefetchEnter?: (id: string) => void;
  onPrefetchLeave?: (id: string) => void;
  onAction?: (row: ThreadTableRow) => void;
  nudged?: ReadonlySet<string>;
  orgId?: string;
  command?: (id: string) => ThreadCommand;
  onClosed?: () => void;
}) {
  const tbodyRef = useRef<HTMLTableSectionElement | null>(null);
  const limit = COLLAPSED_ROWS[label];
  const shown = limit && !isExpanded && rows.length > limit ? rows.slice(0, limit) : rows;
  const window = useVirtualWindow({
    count: isFolded ? 0 : shown.length,
    threshold: THREAD_TABLE_VIRTUAL_THRESHOLD,
    estimateRowHeight: THREAD_TABLE_ROW_HEIGHT,
    overscan: 12,
    containerRef: tbodyRef,
    resetKey: label,
  });
  const renderedRows = isFolded ? [] : shown.slice(window.start, window.end);
  return <TableBody ref={tbodyRef} aria-label={label ? `${label} threads` : undefined}
    className="thread-list-group [overflow-anchor:none] [&>.list-row]:[content-visibility:auto] [&>.list-row]:[contain-intrinsic-size:auto_3.5rem]">
    {label && <tr className="@max-xl/table:block"><th colSpan={columns} scope="colgroup" className="px-2 pt-4 pb-2 text-left font-sans text-label font-medium tracking-wider text-muted-foreground uppercase @max-xl/table:block">
      <Button type="button" variant="ghost" size="xs" className="uppercase" aria-expanded={!isFolded} onClick={onToggleFold}>
        {isFolded ? <ChevronRight size={14} aria-hidden="true" /> : <ChevronDown size={14} aria-hidden="true" />}{label}<span className="font-normal">{rows.length}</span>
      </Button>
    </th></tr>}
    {!isFolded && window.topPad > 0 && <tr aria-hidden="true" className="pointer-events-none"><td colSpan={columns} style={{ height: window.topPad, padding: 0, border: 0 }} /></tr>}
    {renderedRows.map((row, offsetIndex) => {
      const index = window.start + offsetIndex;
      const updated = formatUpdated(row.updatedAt);
      return <TableRow key={row.id} data-virtual-index={index} className="list-row cursor-pointer"
        onPointerEnter={onPrefetchEnter ? () => onPrefetchEnter(row.id) : undefined}
        onPointerLeave={onPrefetchLeave ? () => onPrefetchLeave(row.id) : undefined}
        onClick={() => onOpen(row.id)}>
        <TableCell className="min-w-0">
          <TableTitle className="list-row-title" title={row.title} dir="auto"
            onFocus={onPrefetchEnter ? () => onPrefetchEnter(row.id) : undefined}
            onBlur={onPrefetchLeave ? () => onPrefetchLeave(row.id) : undefined}
            onClick={() => onOpen(row.id)}>
            <TableTitleText>{row.title}</TableTitleText>
          </TableTitle>
        </TableCell>
        <TableCell className="list-row-trailing">
          {row.statusKey === "waiting" ? <Tooltip>
            <TooltipTrigger closeOnClick={false} render={<span tabIndex={0} role="group" className="inline-flex rounded-full outline-none focus-visible:outline-2 focus-visible:outline-stroke-strong" />}
              aria-label={row.statusContext || row.status} onClick={event => event.stopPropagation()}>
              <StatusPill tone="waiting">Waiting</StatusPill>
            </TooltipTrigger>
            <TooltipContent role="tooltip">{row.statusContext || row.status}</TooltipContent>
          </Tooltip> : row.activity ?? <StatusPill tone={TONES[row.statusKey ?? row.state ?? ""]}>{row.status}</StatusPill>}
        </TableCell>
        {hasDetail && <TableCell className="hidden min-w-0 @3xl/table:table-cell @max-xl/table:block @max-xl/table:basis-full @max-xl/table:order-last @max-xl/table:empty:hidden">
          {/* Done with an action means unreviewed commits, including when the action nudges their owner. */}
          {row.detail ? <span className={row.statusKey === "done" && row.action ? "block truncate text-foreground" : "block truncate text-muted-foreground"} title={row.detail}>{row.detail}</span> : null}
        </TableCell>}
        <TableCell className="hidden min-w-0 @xl/table:table-cell">
          {row.creator ? <Tooltip>
            <TooltipTrigger closeOnClick={false} render={<span tabIndex={0} role="img" className="inline-flex rounded-full outline-none focus-visible:outline-2 focus-visible:outline-stroke-strong" />}
              aria-label={`Owner: ${row.creator}`} onClick={event => event.stopPropagation()}>
              <PersonAvatar name={row.creator} size="sm" />
            </TooltipTrigger>
            <TooltipContent role="tooltip">{row.creator}</TooltipContent>
          </Tooltip> : <span className="text-muted-foreground">Unknown</span>}
        </TableCell>
        <TableCell className="hidden whitespace-nowrap text-muted-foreground @xl/table:table-cell @max-xl/table:block @max-xl/table:empty:hidden">
          {updated.short && <time dateTime={row.updatedAt} title={updated.full}>{updated.short}</time>}
        </TableCell>
        {hasAction && <TableCell className="text-right @max-xl/table:empty:hidden">
          <span className="inline-flex items-center justify-end gap-2" onClick={event => event.stopPropagation()}>
            {row.action && onAction && (row.action.kind === "nudge" && nudged?.has(row.id)
              ? <Button size="xs" variant="outline" disabled title={`You nudged ${row.action.recipientName || "them"}. You can nudge again in 24 hours.`}>Nudged · just now</Button>
              : <Button size="xs" variant="outline" onClick={() => onAction(row)}>{ACTION_LABEL[row.action.kind]}</Button>)}
            {hasClosure && row.canClose && row.statusKey && command && <ThreadClosure size="xs" threadId={row.id} orgId={orgId} projectId={row.projectId}
              status={{ key: row.statusKey, label: row.status, detail: row.detail ?? null, waitingOn: null, action: row.action ?? null }}
              canClose command={command(row.id)} onDone={onClosed} />}
          </span>
        </TableCell>}
      </TableRow>;
    })}
    {!isFolded && window.bottomPad > 0 && <tr aria-hidden="true" className="pointer-events-none"><td colSpan={columns} style={{ height: window.bottomPad, padding: 0, border: 0 }} /></tr>}
    {!isFolded && shown.length < rows.length && <tr className="@max-xl/table:block"><td colSpan={columns} className="px-2 py-2 @max-xl/table:block"><Button type="button" variant="ghost" size="xs" className="text-muted-foreground" onClick={onToggleExpand}>Show all {rows.length}</Button></td></tr>}
  </TableBody>;
}
