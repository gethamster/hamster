import { repositoryLabel } from './repository-label.mjs';
import { useMemo, useState, type ReactNode } from 'react';
import { Columns3, GitBranch, GitPullRequest, Table2 } from 'lucide-react';
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from './components/ui/table';
import { Item, ItemContent, ItemDescription, ItemMedia, ItemTitle } from './components/ui/item';
import { ListToolbar } from './components/ListToolbar';
import { ListDisplay } from './components/ListDisplay';
import { SearchInput } from './components/SearchInput';
import { EmptyList } from './components/EmptyList';
import { useListLayout } from './components/useListLayout';
import { LoadingPulse } from './components/LoadingPulse';
import { changeLabels } from './change-labels.mjs';
import { plainText, releaseTitle } from './change-title.mjs';
import { navigateReleases, type ReleaseChange } from './release-changes';
import { ChangeStatus, CommitId } from './release-parts';

const stages: { title: string; states: ReleaseChange['state'][] }[] = [
  { title: 'In progress', states: ['available', 'draft'] },
  { title: 'Awaiting approval', states: ['pending'] },
  { title: 'Needs attention', states: ['held'] },
  { title: 'Approved', states: ['approved', 'merging'] },
  { title: 'Completed', states: ['merged', 'closed', 'rejected'] },
];
const sourceLabels = { our_git: 'Our Git', github: 'GitHub' };

function ChangeIcon({ change }: { change: ReleaseChange }) {
  const Icon = change.provider === 'github' ? GitPullRequest : GitBranch;
  return <Icon size={16} className="shrink-0 text-muted-foreground" aria-hidden="true" />;
}

/** Where a change sits: its thread, then its repository. */
function origin(change: ReleaseChange, thread: string | null) {
  return [thread && `on ${thread}`, repositoryLabel(change.repository)].filter(Boolean).join(' · ');
}

export function ChangeCollection({ changes, loading, error, projectId, orgId, actions }: {
  changes: ReleaseChange[]; loading: boolean; error: boolean; projectId: string; orgId: string; actions?: ReactNode;
}) {
  const [query, setQuery] = useState('');
  const [statuses, setStatuses] = useState<string[]>([]);
  const [sources, setSources] = useState<string[]>([]);
  const [layout, setLayout] = useListLayout(`studio:releases:${orgId}:${projectId}:layout`, 'table');
  const normalizedQuery = query.trim().toLocaleLowerCase();
  const matches = useMemo(() => changes.filter(change => (!statuses.length || statuses.includes(change.state))
    && (!sources.length || sources.includes(change.provider))
    && [change.title, change.threadTitle, change.description, change.repository, change.branch, change.baseBranch, change.author, change.headSha, changeLabels[change.state]]
      .some(value => value?.toLocaleLowerCase().includes(normalizedQuery))), [changes, statuses, sources, normalizedQuery]);
  const open = (change: ReleaseChange) => navigateReleases(projectId, { change: change.id, file: null });
  return <div className="flex min-h-0 min-w-0 flex-1 flex-col">
    <ListToolbar search={<SearchInput label="Search changes" value={query} onChange={setQuery} />} filters={[
      { ariaLabel: 'Filter change status', singularLabel: 'Status', pluralLabel: 'Statuses', values: statuses, onChange: setStatuses,
        options: Object.entries(changeLabels).map(([value, label]) => ({ value, label })) },
      ...(new Set(changes.map(change => change.provider)).size > 1 || sources.length ? [{ ariaLabel: 'Filter change source', singularLabel: 'Source', pluralLabel: 'Sources', values: sources, onChange: setSources,
        options: Object.entries(sourceLabels).map(([value, label]) => ({ value, label })) }] : []),
    ]} actions={<>{actions}<ListDisplay view={layout === 'grid' ? 'grid' : 'table'} onView={value => setLayout(value === 'grid' ? 'grid' : 'table')}
      viewLabel="Change view" views={[{ value: 'table', label: 'Table', icon: Table2 }, { value: 'grid', label: 'Kanban', icon: Columns3 }]} /></>} />
    {loading ? <LoadingPulse label="Loading changes…" />
      : !matches.length ? (!error || changes.length > 0) && <EmptyList message={changes.length ? 'No changes match your filters.' : 'No source changes to review.'} />
      : layout === 'grid' ? <ChangeBoard changes={matches} onOpen={open} />
      : <ChangeTable changes={matches} onOpen={open} />}
  </div>;
}

/** The changes as a table: Change, Status, Source and Author. Below the md width each row stacks, the title and its
 * context first, then the state, branch and author, so the page never scrolls sideways. The `list-row*` classes are
 * test hooks. */
function ChangeTable({ changes, onOpen }: { changes: ReleaseChange[]; onOpen: (change: ReleaseChange) => void }) {
  return <div className="-mx-2"><Table aria-label="Changes" surface="plain" className="table-fixed max-md:block">
    <TableHeader className="max-md:hidden"><TableRow>
      <TableHead>Change</TableHead><TableHead className="w-44">Status</TableHead><TableHead className="w-64">Source</TableHead><TableHead className="w-36">Author</TableHead>
    </TableRow></TableHeader>
    <TableBody className="max-md:block">{changes.map(change => {
      const named = releaseTitle(change);
      const description = change.description ? plainText(change.description) : '';
      return <TableRow key={change.id} className="list-row cursor-pointer max-md:flex max-md:flex-wrap max-md:items-center max-md:gap-x-3 max-md:gap-y-1.5 max-md:px-2 max-md:py-2.5" onClick={() => onOpen(change)}>
        <TableCell className="min-w-0 py-2.5 align-top max-md:w-full max-md:p-0">
          <button type="button" className="list-row-title flex w-full min-w-0 items-center gap-2 rounded-md text-left font-medium focus-visible:outline-2"
            title={named.title} dir="auto" onClick={event => { event.stopPropagation(); onOpen(change); }}>
            <ChangeIcon change={change} /><span className="min-w-0 truncate">{named.title}</span>
          </button>
          <div className="list-row-subtitle mt-0.5 truncate pl-6 text-xs text-muted-foreground" title={change.repository}>{origin(change, named.thread)}</div>
          {description && <div className="change-description mt-0.5 truncate pl-6 text-xs text-muted-foreground" title={description}>{description}</div>}
        </TableCell>
        <TableCell className="py-2.5 align-top max-md:p-0 max-md:pl-6"><ChangeStatus state={change.state} /></TableCell>
        <TableCell className="min-w-0 py-2.5 align-top text-xs max-md:min-w-0 max-md:flex-1 max-md:p-0">
          <div className="truncate" title={`${change.branch} → ${change.baseBranch}`}>{change.branch} → {change.baseBranch}</div>
          <CommitId sha={change.headSha} className="mt-0.5 block max-md:hidden" />
        </TableCell>
        <TableCell className="truncate py-2.5 align-top text-sm max-md:p-0 max-md:text-xs max-md:text-muted-foreground" title={change.author || undefined}>{change.author || '—'}</TableCell>
      </TableRow>;
    })}</TableBody>
  </Table></div>;
}

/** The changes by stage, one column each, scrolling sideways when the columns do not fit. */
function ChangeBoard({ changes, onOpen }: { changes: ReleaseChange[]; onOpen: (change: ReleaseChange) => void }) {
  return <div className="flex gap-3 overflow-x-auto pb-3" aria-label="Changes by status">
    {stages.filter(stage => changes.some(change => stage.states.includes(change.state))).map(stage => <section key={stage.title} aria-label={stage.title}
      className="flex min-w-60 flex-1 flex-col gap-2 rounded-lg bg-surface-panel p-2 max-md:min-w-[85%]">
      <h2 className="m-0 px-1 py-0.5 text-xs font-medium text-muted-foreground">{stage.title}</h2>
      {changes.filter(change => stage.states.includes(change.state)).map(change => {
        const named = releaseTitle(change);
        return <Item key={change.id} variant="outline" size="sm" className="list-row items-start bg-background p-3 text-left hover:bg-hover-solid"
          title={named.title} render={<button type="button" onClick={() => onOpen(change)} />}>
          <ItemMedia className="h-5 w-5"><ChangeIcon change={change} /></ItemMedia>
          <ItemContent className="min-w-0 gap-1">
            <ItemTitle className="list-row-title line-clamp-none w-full wrap-anywhere" dir="auto">{named.title}</ItemTitle>
            <ItemDescription className="list-row-subtitle truncate text-xs">{[origin(change, named.thread), change.author].filter(Boolean).join(' · ')}</ItemDescription>
          </ItemContent>
          <div className="flex basis-full items-center justify-between gap-2 pl-7.5"><ChangeStatus state={change.state} /><CommitId sha={change.headSha} /></div>
        </Item>;
      })}
    </section>)}
  </div>;
}
