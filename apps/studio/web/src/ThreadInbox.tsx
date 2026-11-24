import type { ReactNode } from "react";
import { MessageCircle } from "lucide-react";
import { Button } from "@/components/ui/button";
import { ListDisplay } from "./components/ListDisplay";
import { ListPanel } from "./components/ListPanel";
import { SearchInput } from "./components/SearchInput";

/** The statuses the threads page filters by. A thread has no type: every thread is listed the same way. */
export const THREAD_STATUS_FILTERS = ["Needs you", "Pinned", "Working", "Open", "Done"];
/** How the threads page can group its rows. */
export const THREAD_GROUPS = ["None", "Status"];

type ThreadInboxProps = {
  query: string;
  onQuery: (query: string) => void;
  filter: string[];
  onFilter: (filter: string[]) => void;
  group: string;
  onGroup: (group: string) => void;
  onAskChief: () => void;
  children: ReactNode;
};

/** The threads page: its header, search, Status filter and grouping around the rows it is given. */
export function ThreadInbox({ query, onQuery, filter, onFilter, group, onGroup, onAskChief, children }: ThreadInboxProps) {
  return (
    <ListPanel
      className="thread-inbox"
      title="Threads"
      actions={<Button variant="ghost" size="icon" aria-label="Ask Chief" title="Ask Chief" onClick={onAskChief}><MessageCircle size={18} /></Button>}
      search={<SearchInput label="Search threads" value={query} onChange={onQuery} />}
      filters={[
        { ariaLabel: "Filter thread status", singularLabel: "Status", pluralLabel: "Statuses", values: filter, onChange: onFilter,
          options: THREAD_STATUS_FILTERS.map(value => ({ value, label: value })) },
      ]}
      toolbarActions={<ListDisplay group={group} onGroup={onGroup} groups={THREAD_GROUPS.map(value => ({ value, label: value }))} />}
    >
      <div className="thread-list">{children}</div>
    </ListPanel>
  );
}
