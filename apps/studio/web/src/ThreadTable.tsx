import { MessageCircle } from "lucide-react";
import type { ReactNode } from "react";
import { PersonAvatar } from "./components/PersonAvatar";
import { StatusPill, type StatusTone } from "./components/StatusPill";
import { Table, TableBody, TableCell, TableHeader, TableRow, TableSortHead, TableTitle } from "./components/ui/table";
import { formatUpdated } from "./threads.mjs";

export type ThreadSort = { key: "title" | "status" | "creator" | "updated"; direction: "asc" | "desc" };
export type ThreadTableRow = {
  id: string; title: string; status: string; state?: string; creator?: string | null; updatedAt?: string;
  /** The live activity label, which replaces the plain status words. */
  activity?: ReactNode;
};

const TONES: Record<string, StatusTone> = { "Needs you": "waiting", Done: "done" };

export type ThreadTableGroup = { label: string; rows: ThreadTableRow[] };

/** One sticky header for the grouped thread list; narrow layouts share Knowledge's Name and Status columns. */
export function ThreadTable({ groups, sort, onSort, onOpen }: {
  groups: ThreadTableGroup[]; sort: ThreadSort; onSort: (key: ThreadSort["key"]) => void; onOpen: (id: string) => void;
}) {
  return <Table surface="plain" className="table-fixed" aria-label="Threads">
    <TableHeader>
      <TableRow>
        <TableSortHead direction={sort.key === "title" ? sort.direction : undefined} onSort={() => onSort("title")}><span className="md:hidden">Name</span><span className="hidden md:inline">Title</span></TableSortHead>
        <TableSortHead className="w-48 max-sm:w-36 max-md:text-right" direction={sort.key === "status" ? sort.direction : undefined} onSort={() => onSort("status")}>Status</TableSortHead>
        <TableSortHead className="hidden w-44 md:table-cell" direction={sort.key === "creator" ? sort.direction : undefined} onSort={() => onSort("creator")}>Owner</TableSortHead>
        <TableSortHead className="hidden w-28 md:table-cell" direction={sort.key === "updated" ? sort.direction : undefined} onSort={() => onSort("updated")}>Updated</TableSortHead>
      </TableRow>
    </TableHeader>
    {groups.map(({ label, rows }) => <TableBody key={label} aria-label={label ? `${label} threads` : undefined}
      className="thread-list-group [&>.list-row]:[content-visibility:auto] [&>.list-row]:[contain-intrinsic-size:auto_3.5rem]">
      {label && <tr><th colSpan={4} scope="colgroup" className="px-2 pt-4 pb-2 text-left font-sans text-label font-medium tracking-wider text-muted-foreground uppercase">{label}</th></tr>}
      {rows.map(row => {
        const updated = formatUpdated(row.updatedAt);
        return <TableRow key={row.id} className="list-row cursor-pointer" onClick={() => onOpen(row.id)}>
          <TableCell className="min-w-0">
            <TableTitle className="list-row-title" title={row.title} dir="auto" onClick={() => onOpen(row.id)}>
              <MessageCircle size={16} className="shrink-0 text-muted-foreground" aria-hidden="true" />
              <span className="min-w-0 truncate">{row.title}</span>
            </TableTitle>
          </TableCell>
          <TableCell className="list-row-trailing max-md:text-right">
            {row.activity ?? <StatusPill tone={TONES[row.state ?? ""]}>{row.status}</StatusPill>}
          </TableCell>
          <TableCell className="hidden min-w-0 md:table-cell">
            {row.creator ? <span className="flex min-w-0 items-center gap-2" title={row.creator}><PersonAvatar name={row.creator} size="sm" /><span className="truncate">{row.creator}</span></span> : <span className="text-muted-foreground">Unknown</span>}
          </TableCell>
          <TableCell className="hidden whitespace-nowrap text-muted-foreground md:table-cell">
            <time dateTime={row.updatedAt} title={updated.full}>{updated.short}</time>
          </TableCell>
        </TableRow>;
      })}
    </TableBody>)}
  </Table>;
}
