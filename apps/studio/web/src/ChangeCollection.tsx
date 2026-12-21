import { useMemo, useState, type ReactNode } from 'react';
import { CircleX, Columns3, GitBranch, GitPullRequest, LoaderCircle, Table2, TriangleAlert, Wrench } from 'lucide-react';
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow, TableTitle, TableTitleText } from './components/ui/table';
import { Item, ItemContent, ItemMedia, ItemTitle } from './components/ui/item';
import { ListToolbar } from './components/ListToolbar';
import { ListDisplay } from './components/ListDisplay';
import { SearchInput } from './components/SearchInput';
import { EmptyList } from './components/EmptyList';
import { useListLayout } from './components/useListLayout';
import { LoadingPulse } from './components/LoadingPulse';
import { changeLabels } from './change-labels.mjs';
import { releaseTitle } from './change-title.mjs';
import { navigateReleases, type ReleaseChange } from './release-changes';
import { Tooltip, TooltipContent, TooltipTrigger } from './components/ui/tooltip';
import { result, verdictDisplay } from './verdict-display';
import { ChangeStatus } from './release-parts';
import { useHoverPrefetch } from './hooks/useHoverPrefetch';

const stages: { title: string; states: ReleaseChange['state'][] }[] = [
  { title: 'In progress', states: ['available', 'draft'] },
  { title: 'Awaiting approval', states: ['pending'] },
  { title: 'Needs attention', states: ['held'] },
  { title: 'Approved', states: ['approved', 'merging'] },
  { title: 'Completed', states: ['merged', 'closed', 'rejected'] },
];
const sourceLabels = { our_git: 'Built-in Git', github: 'GitHub' };

// The badge and the filter always refer to the same stage. Use the icon
// beside the title for exceptions, leaving the full results in the review.
function checkNotice(change: ReleaseChange) {
  if (!['available', 'pending'].includes(change.state) || !change.checks?.some(c => c.reportOnly)) return;
  const { footer, blocked, obligations } = verdictDisplay(change, !!change.latestChangeId);
  if (footer === 'Passed') {
    const optional = obligations.filter(c => c.mandatory === false && result(c) === 'Failed').length;
    if (!optional) return;
    return { icon: TriangleAlert, tone: 'text-warning', text: optional === 1 ? 'One optional check failed.' : `${optional} optional checks failed.` };
  }
  if (footer === 'Running') return { icon: LoaderCircle, tone: 'motion-safe:animate-spin text-muted-foreground', text: 'Checking this revision.' };
  if (footer === 'In progress') return { icon: Wrench, tone: 'text-info', text: 'A fix is in progress.' };
  const failed = footer === 'Failed';
  const summary = failed ? 'Checks failed.' : `Verdict · ${footer}.`;
  const effect = blocked ? 'The contract must pass before merging.' : 'This does not block a merge.';
  return { icon: failed ? CircleX : TriangleAlert, tone: failed ? 'text-destructive' : 'text-warning', text: `${summary} ${effect}` };
}

function ChangeIcon({ change, notice }: { change: ReleaseChange; notice: ReturnType<typeof checkNotice> }) {
  if (notice) return <Tooltip>
    <TooltipTrigger render={<span aria-hidden="true" className="inline-flex shrink-0 pt-0.5" />}>
      <notice.icon size={16} className={notice.tone} />
    </TooltipTrigger>
    <TooltipContent>{notice.text}</TooltipContent>
  </Tooltip>;
  const Icon = change.provider === 'github' ? GitPullRequest : GitBranch;
  return <Icon size={16} className="shrink-0 text-muted-foreground" aria-hidden="true" />;
}

export function ChangeCollection({ changes, loading, hideLoadingIndicator = false, error, projectId, orgId, actions, selectedId, onPrefetch }: {
  changes: ReleaseChange[]; loading: boolean; hideLoadingIndicator?: boolean; error: boolean; projectId: string; orgId: string; actions?: ReactNode; selectedId?: string | null; onPrefetch?: (change: ReleaseChange) => void;
}) {
  const prefetch = useHoverPrefetch();
  const [query, setQuery] = useState('');
  const [statuses, setStatuses] = useState<string[]>([]);
  const [sources, setSources] = useState<string[]>([]);
  const [layout, setLayout] = useListLayout(`studio:releases:${orgId}:${projectId}:layout`, 'table');
  const normalizedQuery = query.trim().toLocaleLowerCase();
  const matches = useMemo(() => changes.filter(change => (!statuses.length || statuses.includes(change.state))
    && (!sources.length || sources.includes(change.provider))
    && [change.title, change.threadTitle, change.description, change.repository, change.branch, change.baseBranch, change.author, change.headSha, changeLabels[change.state]]
      .some(value => value?.toLocaleLowerCase().includes(normalizedQuery))), [changes, statuses, sources, normalizedQuery]);
  const open = (change: ReleaseChange) => { prefetch.cancel(change.id); navigateReleases(projectId, { change: change.id, file: null }); };
  const armPrefetch = onPrefetch ? (change: ReleaseChange) => prefetch.schedule(change.id, () => onPrefetch(change)) : undefined;
  const cancelPrefetch = onPrefetch ? (change: ReleaseChange) => prefetch.cancel(change.id) : undefined;
  return <div className="flex min-h-0 min-w-0 flex-1 flex-col">
    <ListToolbar search={<SearchInput label="Search changes" value={query} onChange={setQuery} />} filters={[
      { ariaLabel: 'Filter change status', singularLabel: 'Status', pluralLabel: 'Statuses', values: statuses, onChange: setStatuses,
        options: Object.entries(changeLabels).map(([value, label]) => ({ value, label })) },
      ...(new Set(changes.map(change => change.provider)).size > 1 || sources.length ? [{ ariaLabel: 'Filter change source', singularLabel: 'Source', pluralLabel: 'Sources', values: sources, onChange: setSources,
        options: Object.entries(sourceLabels).map(([value, label]) => ({ value, label })) }] : []),
    ]} actions={<>{actions}<ListDisplay view={layout === 'grid' ? 'grid' : 'table'} onView={value => setLayout(value === 'grid' ? 'grid' : 'table')}
      viewLabel="Change view" views={[{ value: 'table', label: 'Table', icon: Table2 }, { value: 'grid', label: 'Kanban', icon: Columns3 }]} /></>} />
    {loading ? (hideLoadingIndicator ? null : <LoadingPulse label="Loading changes…" />)
      : !matches.length ? (!error || changes.length > 0) && <EmptyList message={changes.length ? 'No changes match your filters.' : 'No source changes to review.'} />
      : layout === 'grid' ? <ChangeBoard changes={matches} onOpen={open} onPrefetchEnter={armPrefetch} onPrefetchLeave={cancelPrefetch} />
      : <ChangeTable changes={matches} onOpen={open} selectedId={selectedId} onPrefetchEnter={armPrefetch} onPrefetchLeave={cancelPrefetch} />}
  </div>;
}

/** Changes use the same name-and-status table as Knowledge; review details live in the open pane. */
function ChangeTable({ changes, onOpen, selectedId, onPrefetchEnter, onPrefetchLeave }: {
  changes: ReleaseChange[]; onOpen: (change: ReleaseChange) => void; selectedId?: string | null;
  onPrefetchEnter?: (change: ReleaseChange) => void; onPrefetchLeave?: (change: ReleaseChange) => void;
}) {
  return <Table aria-label="Changes" surface="plain" className="table-fixed">
    <TableHeader><TableRow>
      <TableHead>Name</TableHead><TableHead className="w-38 @2xl/table:w-64">Status</TableHead>
    </TableRow></TableHeader>
    <TableBody>{changes.map(change => {
      const named = releaseTitle(change);
      const notice = checkNotice(change);
      return <TableRow key={change.id} className="list-row cursor-pointer" data-state={selectedId === change.id ? 'selected' : undefined}
        onPointerEnter={onPrefetchEnter ? () => onPrefetchEnter(change) : undefined}
        onPointerLeave={onPrefetchLeave ? () => onPrefetchLeave(change) : undefined}
        onClick={() => onOpen(change)}>
        <TableCell>
          <TableTitle className="list-row-title" data-change-id={change.id} aria-current={selectedId === change.id ? 'true' : undefined}
            title={notice ? undefined : named.title} aria-description={notice?.text} dir="auto"
            onFocus={onPrefetchEnter ? () => onPrefetchEnter(change) : undefined}
            onBlur={onPrefetchLeave ? () => onPrefetchLeave(change) : undefined}
            onClick={event => { event.stopPropagation(); onOpen(change); }}>
            <ChangeIcon change={change} notice={notice} /><TableTitleText>{named.title}</TableTitleText>
          </TableTitle>
        </TableCell>
        <TableCell><ChangeStatus state={change.state} /></TableCell>
      </TableRow>;
    })}</TableBody>
  </Table>;
}

/** The changes by stage, one column each, scrolling sideways when the columns do not fit. */
function ChangeBoard({ changes, onOpen, onPrefetchEnter, onPrefetchLeave }: {
  changes: ReleaseChange[]; onOpen: (change: ReleaseChange) => void;
  onPrefetchEnter?: (change: ReleaseChange) => void; onPrefetchLeave?: (change: ReleaseChange) => void;
}) {
  return <div className="flex min-w-0 gap-3 overflow-x-auto overscroll-x-contain pb-3" aria-label="Changes by status">
    {stages.filter(stage => changes.some(change => stage.states.includes(change.state))).map(stage => <section key={stage.title} aria-label={stage.title}
      className="flex min-w-72 flex-1 flex-col gap-2 rounded-lg bg-surface-panel p-2">
      <h2 className="m-0 px-1 py-0.5 text-xs font-medium text-muted-foreground">{stage.title}</h2>
      {changes.filter(change => stage.states.includes(change.state)).map(change => {
        const named = releaseTitle(change);
        const notice = checkNotice(change);
        return <Item key={change.id} variant="outline" size="sm" className="list-row items-start bg-background p-3 text-left hover:bg-hover-solid"
          title={notice ? undefined : named.title} aria-description={notice?.text} data-change-id={change.id}
          render={<button type="button"
            onPointerEnter={onPrefetchEnter ? () => onPrefetchEnter(change) : undefined}
            onPointerLeave={onPrefetchLeave ? () => onPrefetchLeave(change) : undefined}
            onFocus={onPrefetchEnter ? () => onPrefetchEnter(change) : undefined}
            onBlur={onPrefetchLeave ? () => onPrefetchLeave(change) : undefined}
            onClick={() => onOpen(change)} />}>
          <ItemMedia className="h-5 w-5"><ChangeIcon change={change} notice={notice} /></ItemMedia>
          <ItemContent className="min-w-0 gap-1">
            <ItemTitle className="list-row-title line-clamp-none w-full wrap-anywhere" dir="auto">{named.title}</ItemTitle>
          </ItemContent>
          <div className="basis-full pl-7.5"><ChangeStatus state={change.state} /></div>
        </Item>;
      })}
    </section>)}
  </div>;
}
