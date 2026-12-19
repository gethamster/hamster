import { useEffect, useState } from 'react';
import { useInfiniteQuery } from '@tanstack/react-query';
import { apiSession, isTransientError, request } from './api';
import { userMessage } from './api-errors.mjs';
import { SearchInput } from './components/SearchInput';
import { StatusRegion } from './components/StatusRegion';
import { Button } from './components/ui/button';
import { displayTitle } from './display-title.mjs';
import { KnowledgeList } from './KnowledgeList';
import type { Summary } from './knowledge-types';
import { knowledgeListPath } from './knowledge.mjs';
import { knowledgeUrl } from './navigation.mjs';

// The citation identifies the Knowledge snapshot. Version history lists only edits to this document.
export type DecisionPin = { id: string; revision: string; title: string; documentRevision?: string };
type Props = { project: string; value?: DecisionPin; onChange: (next?: DecisionPin) => void };
type Page = { revision: string | null; documents?: Summary[]; results?: Summary[]; nextOffset: number | null };
type Cursor = { offset: number; revision?: string };

export function VerdictDecisionPicker({ project, value, onChange }: Props) {
  const session = apiSession();
  if (!session?.projects.some(item => item.id === project)) {
    return <p role="alert">This project’s decisions are unavailable. Refresh the page.</p>;
  }
  if (!value) return <DecisionSearch key={project} project={project} onChange={onChange} />;
  return <div className="flex min-w-0 flex-wrap items-center gap-2 text-sm">
    <a className="min-w-0 font-medium wrap-anywhere underline underline-offset-2" target="_blank" rel="noopener noreferrer"
      href={knowledgeUrl({ project, doc: value.id, version: value.documentRevision ?? value.revision })}
      title={`Document ${value.id}\nKnowledge revision ${value.revision}`}><bdi>{value.title}</bdi></a>
    <span className="text-xs text-muted-foreground">Revision {value.revision.slice(0, 8)}</span>
    <Button type="button" variant="outline" size="sm" onClick={() => onChange()}>Change decision</Button>
  </div>;
}

function DecisionSearch({ project, onChange }: Props) {
  const [input, setInput] = useState('');
  const [query, setQuery] = useState('');
  const term = input.trim();
  useEffect(() => {
    const timer = window.setTimeout(() => setQuery(term), 200);
    return () => window.clearTimeout(timer);
  }, [term]);

  const list = useInfiniteQuery({
    queryKey: ['verdict-decisions', apiSession()?.user.id, project, query],
    enabled: term === query,
    initialPageParam: { offset: 0 } as Cursor,
    retry: false,
    queryFn: ({ signal, pageParam }) => request<Page>(knowledgeListPath(project, {
      query, types: ['decision'], standings: ['accepted'], includeSystem: false,
    }, pageParam, 'updated'), { signal }),
    getNextPageParam: (page): Cursor | undefined => page.nextOffset != null && page.revision
      ? { offset: page.nextOffset, revision: page.revision } : undefined,
  });
  const revision = list.data?.pages[0]?.revision;
  const decisions = list.data?.pages.flatMap(page => page.revision === revision ? page.documents ?? page.results ?? [] : [])
    .filter(item => item.type?.toLowerCase() === 'decision' && item.standing === 'accepted') ?? [];
  const loading = term !== query || list.isPending || list.isRefetching;
  function choose(id: string) {
    const decision = decisions.find(item => item.id === id);
    if (!decision || !revision || loading || list.error) return;
    const pin: DecisionPin = { id, revision, title: displayTitle(decision) };
    if (decision.revision !== revision) pin.documentRevision = decision.revision;
    onChange(pin);
  }

  return <div className="grid min-w-0 gap-2 text-sm">
    <SearchInput label="Search accepted decisions" value={input} onChange={setInput}
      inputProps={{ onKeyDown: event => { if (event.key === 'Enter') event.preventDefault(); } }}
      renderInput={props => <input {...props} placeholder="Search accepted decisions" />} />
    {loading ? <StatusRegion>Loading decisions…</StatusRegion>
      : list.error ? <div role="alert" className="grid justify-items-start gap-2">
        {userMessage(list.error, 'Decisions are unavailable. Refresh the page.')}
        {isTransientError(list.error) && <Button type="button" size="sm" variant="outline" onClick={() => void list.refetch()}>Try again</Button>}
      </div>
      : !decisions.length && !list.hasNextPage ? <StatusRegion>{query ? 'No accepted decisions match. Try another search.' : 'This project has no accepted decisions.'}</StatusRegion>
      : !revision ? <p role="alert">The Knowledge revision is missing. Refresh the page.</p>
      : <div className="max-h-60 min-w-0 overflow-y-auto">
        <KnowledgeList items={decisions} onOpen={choose} onPrefetch={() => {}} />
        {list.hasNextPage && <Button type="button" size="sm" variant="ghost" disabled={list.isFetchingNextPage}
          onClick={() => void list.fetchNextPage()}>{list.isFetchingNextPage ? 'Loading…' : 'Show more decisions'}</Button>}
      </div>}
  </div>;
}
