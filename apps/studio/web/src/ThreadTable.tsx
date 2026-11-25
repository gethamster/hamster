import { ArrowDown, ArrowUp, ChevronsUpDown, MessageCircle } from "lucide-react";
import type { ReactNode } from "react";
import { PersonAvatar } from "./components/PersonAvatar";
import { StatusPill, type StatusTone } from "./components/StatusPill";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "./components/ui/table";
import { formatUpdated } from "./threads.mjs";

export type ThreadSort = { key: "title" | "updated"; direction: "asc" | "desc" };
export type ThreadTableRow = {
  id: string; title: string; status: string; state?: string; creator?: string | null; updatedAt?: string;
  /** The live activity label, which replaces the plain status words. */
  activity?: ReactNode;
};

const TONES: Record<string, StatusTone> = { "Needs you": "waiting", Done: "done" };

function SortHead({ label, sortKey, sort, onSort, className }: { label: string; sortKey: ThreadSort["key"]; sort: ThreadSort; onSort: (key: ThreadSort["key"]) => void; className?: string }) {
  const active = sort.key === sortKey;
  const Icon = !active ? ChevronsUpDown : sort.direction === "asc" ? ArrowUp : ArrowDown;
  return <TableHead className={className} aria-sort={active ? (sort.direction === "asc" ? "ascending" : "descending") : "none"}>
    <button type="button" className="-ml-1 inline-flex items-center gap-1 rounded-md px-1 py-0.5 hover:text-foreground focus-visible:outline-2" onClick={() => onSort(sortKey)}>
      {label}<Icon size={12} aria-hidden="true" />
    </button>
  </TableHead>;
}

export type ThreadTableGroup = { label: string; rows: ThreadTableRow[] };

/** The threads as one table: Title, Status, Owner and Updated, its header row kept in place by the shared Table while
 * the list scrolls. Grouped, each group is a body of its own under a small uppercase label row. Rows off screen skip
 * layout and paint, so a long loaded list stays cheap without windowing. Below the md width each row stacks: the
 * title on its own line, then the status, owner and age under it, so the page never scrolls sideways. The
 * `list-row*` and `thread-list-group` classes are test hooks. */
export function ThreadTable({ groups, sort, onSort, onOpen }: {
  groups: ThreadTableGroup[]; sort: ThreadSort; onSort: (key: ThreadSort["key"]) => void; onOpen: (id: string) => void;
}) {
  return <div className="-mx-2"><Table surface="plain" className="table-fixed max-md:block" aria-label="Threads">
    <TableHeader className="max-md:hidden">
      <TableRow>
        <SortHead label="Title" sortKey="title" sort={sort} onSort={onSort} />
        <TableHead className="w-48">Status</TableHead>
        <TableHead className="w-44">Owner</TableHead>
        <SortHead label="Updated" sortKey="updated" sort={sort} onSort={onSort} className="w-28" />
      </TableRow>
    </TableHeader>
    {groups.map(({ label, rows }) => <TableBody key={label} aria-label={label ? `${label} threads` : undefined}
      className="thread-list-group max-md:block [&>.list-row]:[content-visibility:auto] [&>.list-row]:[contain-intrinsic-size:auto_3.5rem]">
      {label && <tr className="max-md:block">
        <th colSpan={4} scope="colgroup" className="px-2 pt-4 pb-2 text-left font-sans text-label font-medium tracking-wider text-muted-foreground uppercase max-md:block">{label}</th>
      </tr>}
      {rows.map(row => <ThreadTableRowView key={row.id} row={row} onOpen={onOpen} />)}
    </TableBody>)}
  </Table></div>;
}

function ThreadTableRowView({ row, onOpen }: { row: ThreadTableRow; onOpen: (id: string) => void }) {
  const updated = formatUpdated(row.updatedAt);
  return <TableRow className="list-row cursor-pointer max-md:flex max-md:flex-wrap max-md:items-center max-md:gap-x-3 max-md:gap-y-1 max-md:px-2 max-md:py-2" onClick={() => onOpen(row.id)}>
    <TableCell className="min-w-0 max-md:w-full max-md:p-0">
      <button type="button" className="list-row-title flex w-full min-w-0 items-center gap-2 rounded-md text-left font-medium focus-visible:outline-2" title={row.title} dir="auto"
        onClick={event => { event.stopPropagation(); onOpen(row.id); }}>
        <MessageCircle size={16} className="shrink-0 text-muted-foreground" aria-hidden="true" />
        <span className="min-w-0 truncate">{row.title}</span>
      </button>
    </TableCell>
    <TableCell className="list-row-trailing max-md:p-0">
      {row.activity ?? <StatusPill tone={TONES[row.state ?? ""]}>{row.status}</StatusPill>}
    </TableCell>
    <TableCell className="min-w-0 max-md:p-0 max-md:text-xs">
      {row.creator ? <span className="flex min-w-0 items-center gap-2" title={row.creator}><PersonAvatar name={row.creator} size="sm" /><span className="truncate">{row.creator}</span></span> : <span className="text-muted-foreground">Unknown</span>}
    </TableCell>
    <TableCell className="whitespace-nowrap text-muted-foreground max-md:ml-auto max-md:p-0 max-md:text-xs">
      <time dateTime={row.updatedAt} title={updated.full}>{updated.short}</time>
    </TableCell>
  </TableRow>;
}
