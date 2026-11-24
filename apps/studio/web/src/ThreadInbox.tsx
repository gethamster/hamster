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
  /** The owner filter's choices: "Mine" first, then each other person or agent who owns a listed thread. */
  ownerOptions?: { value: string; label: string }[];
  owners?: string[];
  onOwners?: (owners: string[]) => void;
  onAskChief: () => void;
  children: ReactNode;
};

/** The threads page: its header, search, Status and Owner filters and grouping around the rows it is given. */
export function ThreadInbox({ query, onQuery, filter, onFilter, group, onGroup, ownerOptions = [], owners = [], onOwners = () => {}, onAskChief, children }: ThreadInboxProps) {
  return (
    <ListPanel
      className="thread-inbox"
      title="Threads"
      // Below md the mobile top bar already carries Ask Chief.
      actions={<Button variant="ghost" size="icon" className="max-md:hidden" aria-label="Ask Chief" title="Ask Chief" onClick={onAskChief}><MessageCircle size={18} /></Button>}
      search={<SearchInput label="Search threads" value={query} onChange={onQuery} />}
      filters={[
        { ariaLabel: "Filter thread status", singularLabel: "Status", pluralLabel: "Statuses", values: filter, onChange: onFilter,
          options: THREAD_STATUS_FILTERS.map(value => ({ value, label: value })) },
        ...(ownerOptions.length ? [{ ariaLabel: "Filter thread owner", singularLabel: "Owner", pluralLabel: "Owners", values: owners, onChange: onOwners, options: ownerOptions }] : []),
      ]}
      toolbarActions={<ListDisplay group={group} onGroup={onGroup} groups={THREAD_GROUPS.map(value => ({ value, label: value }))} />}
    >
      <div className="thread-list">{children}</div>
    </ListPanel>
  );
}

/** One group of the threads page, under its small uppercase label when the page is grouped. Rows off screen skip
 * layout and paint, so a long loaded list stays cheap without windowing. `thread-list-group` is a test hook. */
export function ThreadListGroup({ label, children }: { label?: string; children: ReactNode }) {
  return <section className="thread-list-group [&>.list-row]:[content-visibility:auto] [&>.list-row]:[contain-intrinsic-size:auto_3.5rem]">
    {label && <h2 className="m-0 pt-4 pb-2 font-sans text-label font-medium tracking-wider text-muted-foreground uppercase">{label}</h2>}
    {children}
  </section>;
}
