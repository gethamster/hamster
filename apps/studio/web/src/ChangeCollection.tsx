import { repositoryLabel } from './repository-label.mjs';
import { useMemo, useState, type ReactNode } from 'react';
import { Columns3, GitBranch, GitPullRequest, Table2 } from 'lucide-react';
import { Button } from './components/ui/button';
import { Badge } from './components/ui/badge';
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from './components/ui/table';
import { ListToolbar } from './components/ListToolbar';
import { ListDisplay } from './components/ListDisplay';
import { ListRow } from './components/ListRow';
import { SearchInput } from './components/SearchInput';
import { EmptyList } from './components/EmptyList';
import { useListLayout } from './components/useListLayout';
import { LoadingPulse } from './components/LoadingPulse';
import { changeLabels } from './change-labels.mjs';
import { plainText, releaseTitle } from './change-title.mjs';
import { navigateReleases, type ReleaseChange } from './release-changes';

const stages: { title: string; states: ReleaseChange['state'][] }[] = [
  { title: 'In progress', states: ['available', 'draft'] },
  { title: 'Awaiting approval', states: ['pending'] },
  { title: 'Needs attention', states: ['held'] },
  { title: 'Approved', states: ['approved', 'merging'] },
  { title: 'Completed', states: ['merged', 'closed', 'rejected'] },
];
const sourceLabels = { our_git: 'Our Git', github: 'GitHub' };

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
  const status = (change: ReleaseChange) => <Badge variant={change.state === 'held' ? 'destructive' : 'secondary'}>{changeLabels[change.state]}</Badge>;
  const icon = (change: ReleaseChange) => change.provider === 'github' ? <GitPullRequest size={16} /> : <GitBranch size={16} />;
  return <div className="release-collection">
    <ListToolbar search={<SearchInput label="Search changes" value={query} onChange={setQuery} />} filters={[
      { ariaLabel: 'Filter change status', singularLabel: 'Status', pluralLabel: 'Statuses', values: statuses, onChange: setStatuses,
        options: Object.entries(changeLabels).map(([value, label]) => ({ value, label })) },
      ...(new Set(changes.map(change => change.provider)).size > 1 || sources.length ? [{ ariaLabel: 'Filter change source', singularLabel: 'Source', pluralLabel: 'Sources', values: sources, onChange: setSources,
        options: Object.entries(sourceLabels).map(([value, label]) => ({ value, label })) }] : []),
    ]} actions={<>{actions}<ListDisplay view={layout === 'grid' ? 'grid' : 'table'} onView={value => setLayout(value === 'grid' ? 'grid' : 'table')}
      viewLabel="Change view" views={[{ value: 'table', label: 'Table', icon: Table2 }, { value: 'grid', label: 'Kanban', icon: Columns3 }]} /></>} />
    {loading ? <LoadingPulse label="Loading changes…" />
      : !matches.length ? (!error || changes.length > 0) && <EmptyList message={changes.length ? 'No changes match your filters.' : 'No source changes to review.'} />
      : layout === 'grid' ? <div className="release-board" aria-label="Changes by status">{stages.filter(stage => matches.some(change => stage.states.includes(change.state))).map(stage => <section className="release-board-column" key={stage.title} aria-label={stage.title}>
        <h2>{stage.title}</h2>
        {matches.filter(change => stage.states.includes(change.state)).map(change => { const named = releaseTitle(change); return <div className="release-board-card" key={change.id} title={named.title}><ListRow icon={icon(change)} title={named.title}
          subtitle={[named.thread && `on ${named.thread}`, repositoryLabel(change.repository), change.author].filter(Boolean).join(' · ')} onClick={() => open(change)} />
          <div className="release-board-meta">{status(change)}<code title={change.headSha}>{change.headSha.slice(0, 7)}</code></div></div>; })}
      </section>)}</div>
      : <Table aria-label="Changes" className="release-table" surface="plain"><TableHeader><TableRow><TableHead>Change</TableHead><TableHead>Status</TableHead><TableHead>Source</TableHead><TableHead>Author</TableHead></TableRow></TableHeader>
        <TableBody>{matches.map(change => { const named = releaseTitle(change); return <TableRow key={change.id} onClick={() => open(change)}>
          <TableCell><Button variant="ghost" className="release-table-title" onClick={event => { event.stopPropagation(); open(change); }}>{icon(change)}<span>{named.title}</span></Button>
            <div className="release-table-meta" title={change.repository}>{[named.thread && `on ${named.thread}`, repositoryLabel(change.repository)].filter(Boolean).join(' · ')}</div>
            {change.description && <div className="change-description mt-1 line-clamp-1 max-w-60 pl-6 sm:max-w-xl text-xs whitespace-normal text-muted-foreground" title={plainText(change.description)}>{plainText(change.description)}</div>}</TableCell>
          <TableCell>{status(change)}</TableCell><TableCell><span className="release-branch" title={`${change.branch} → ${change.baseBranch}`}>{change.branch} → {change.baseBranch}</span><code className="release-table-meta" title={change.headSha}>{change.headSha.slice(0, 7)}</code></TableCell>
          <TableCell>{change.author || '—'}</TableCell>
        </TableRow>; })}</TableBody></Table>}
  </div>;
}
