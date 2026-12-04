import type { ReactNode } from "react";
import { PageAddAction } from "./components/PageAddAction";
import { ListDisplay } from "./components/ListDisplay";
import { ListPanel } from "./components/ListPanel";
import { SearchInput } from "./components/SearchInput";

/** The statuses the threads page filters by. A thread has no type: every thread is listed the same way. Open is every
 * status but Done and Closed. */
export const THREAD_STATUS_FILTERS = [
  { value: "open", label: "Open" },
  { value: "needs_you", label: "Needs you" }, { value: "waiting", label: "Waiting" }, { value: "in_progress", label: "In progress" },
  { value: "idle", label: "Idle" }, { value: "not_started", label: "Not started" }, { value: "failed", label: "Failed" },
  { value: "done", label: "Done" }, { value: "closed", label: "Closed" }, { value: "Pinned", label: "Pinned" },
];
/** The page opens on the threads still open; the filter reaches the finished ones. */
export const DEFAULT_THREAD_FILTER = ["open"];
/** How the threads page can group its rows. */
export const THREAD_GROUPS = ["None", "Status"];
/** How the threads page can sort its rows; the table's column headers sort too, and stacked phone rows have none. */
export const THREAD_SORTS = [{ value: "updated", label: "Updated" }, { value: "title", label: "Title" }, { value: "status", label: "Status" }, { value: "creator", label: "Owner" }];

type ThreadInboxProps = {
  query: string;
  onQuery: (query: string) => void;
  filter: string[];
  onFilter: (filter: string[]) => void;
  group: string;
  onGroup: (group: string) => void;
  /** The owner filter's choices: "Mine" first, then each other person or agent who owns a listed thread. */
  ownerOptions?: { value: string; label: string }[];
  owners?: string[];
  onOwners?: (owners: string[]) => void;
  onAskChief: () => void;
  /** The column the rows are sorted by, and a choice of another one. */
  sort?: string;
  onSort?: (sort: string) => void;
  children: ReactNode;
};

/** The threads page: its header, search, Status and Owner filters and grouping around the rows it is given. */
export function ThreadInbox({ query, onQuery, filter, onFilter, group, onGroup, ownerOptions = [], owners = [], onOwners = () => {}, onAskChief, sort, onSort, children }: ThreadInboxProps) {
  return (
    <ListPanel
      className="thread-inbox"
      title="Threads"
      actions={<PageAddAction label="Ask Chief" onClick={onAskChief} />}
      search={<SearchInput label="Search threads" value={query} onChange={onQuery} />}
      filters={[
        { ariaLabel: "Filter thread status", singularLabel: "Status", pluralLabel: "Statuses", values: filter, onChange: onFilter,
          options: THREAD_STATUS_FILTERS },
        ...(ownerOptions.length ? [{ ariaLabel: "Filter thread owner", singularLabel: "Owner", pluralLabel: "Owners", values: owners, onChange: onOwners, options: ownerOptions }] : []),
      ]}
      toolbarActions={<ListDisplay label={sort && onSort ? "Group by" : ""} group={group} onGroup={onGroup} groups={THREAD_GROUPS.map(value => ({ value, label: value }))}
        sections={sort && onSort ? [{ label: "Sort by", ariaLabel: "Sort threads", value: sort, onChange: onSort, options: THREAD_SORTS }] : []} />}
    >
      <div className="thread-list flex min-h-0 flex-1 flex-col">{children}</div>
    </ListPanel>
  );
}
