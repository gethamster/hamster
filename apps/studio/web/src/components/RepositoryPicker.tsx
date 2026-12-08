import { GitBranch } from 'lucide-react';
import { cn } from 'cn';
import { SettingsActions } from './SettingsSection';
import { repositoryLabel, repositoryShortLabel } from '../repository-label.mjs';
import { useState, type ReactNode } from 'react';
import { Field, formClass } from '../admin/AdminControls';
import { Button } from './ui/button';
import { Input } from './ui/input';

/** `locked`: selected and bound to someone else, so this person cannot choose it again; its base branch can still change and it can still be removed. Says why. */
export type PickerRepository = { key: string; fullName: string; defaultBranch: string; locked?: string };
export type PickedRepository = { key: string; branch: string };

function repositoryOwner(fullName: string) {
  const slash = fullName.indexOf('/');
  return slash > 0 ? fullName.slice(0, slash) : '';
}

/**
 * The project repository chooser shared by every source provider: a list of
 * repositories, each with its base branch once chosen. `compatible` limits
 * which repositories can be combined (one GitHub account). `embedded` renders
 * flush inside a parent card with inline branch pills and a single footer bar.
 */
export function RepositoryPicker({ legend, repositories, initial, compatible, busy, notes, embedded = false, footerStart, onSave, onCancel }: {
  legend: string;
  repositories: PickerRepository[];
  initial: PickedRepository[];
  compatible?: (chosen: string, next: string) => boolean;
  busy: boolean;
  notes?: ReactNode;
  embedded?: boolean;
  footerStart?: ReactNode;
  onSave: (chosen: PickedRepository[]) => void;
  onCancel?: () => void;
}) {
  const [chosen, setChosen] = useState<string[]>(() => initial.map(item => item.key));
  const [branches, setBranches] = useState<Record<string, string>>(() => Object.fromEntries(initial.map(item => [item.key, item.branch])));
  const [query, setQuery] = useState('');
  const [replaceNotice, setReplaceNotice] = useState('');
  const branch = (repository: PickerRepository) => branches[repository.key] ?? repository.defaultBranch;
  const trimmedQuery = query.trim().toLowerCase();
  const visible = trimmedQuery
    ? repositories.filter(repository =>
        repository.fullName.toLowerCase().includes(trimmedQuery)
        || repositoryLabel(repository.fullName).toLowerCase().includes(trimmedQuery))
    : repositories;
  const distinctOwners = new Set(repositories.map(repository => repositoryOwner(repository.fullName)).filter(Boolean));
  const grouped = distinctOwners.size > 1;
  const groups: { owner: string; items: PickerRepository[] }[] = [];
  if (grouped) {
    for (const repository of visible) {
      const owner = repositoryOwner(repository.fullName) || 'Other';
      const existing = groups.find(group => group.owner === owner);
      if (existing) existing.items.push(repository);
      else groups.push({ owner, items: [repository] });
    }
  }
  function toggle(key: string) {
    if (chosen.includes(key)) {
      setChosen(current => current.filter(item => item !== key));
      setReplaceNotice('');
      return;
    }
    const removed = compatible ? chosen.filter(item => !compatible(item, key)) : [];
    setChosen(current => [...current.filter(item => !compatible || compatible(item, key)), key]);
    if (removed.length > 0) {
      const nextRepo = repositories.find(item => item.key === key);
      const targetOrg = nextRepo ? repositoryOwner(nextRepo.fullName) : '';
      const replaced = removed.map(removedKey => {
        const repo = repositories.find(item => item.key === removedKey);
        return repo ? repositoryLabel(repo.fullName) : removedKey;
      });
      setReplaceNotice(`Switching to ${targetOrg || (nextRepo ? repositoryLabel(nextRepo.fullName) : 'this account')} replaces ${replaced.join(', ')}.`);
    } else {
      setReplaceNotice('');
    }
  }
  function submit() {
    setReplaceNotice('');
    onSave(chosen.flatMap(key => {
      const repository = repositories.find(item => item.key === key);
      return repository ? [{ key, branch: branch(repository).trim() || repository.defaultBranch }] : [];
    }));
  }
  if (embedded) {
    const renderEmbeddedRepository = (repository: PickerRepository) => {
      const isSelected = chosen.includes(repository.key);
      const displayLabel = grouped ? repositoryShortLabel(repository.fullName) : repositoryLabel(repository.fullName);
      return <div
        key={repository.key}
        className={cn(
          'flex min-w-0 flex-wrap items-center justify-between gap-2 rounded-md px-2 py-1.5 transition-colors',
          isSelected ? 'bg-muted/60' : 'hover:bg-hover',
        )}
      >
        <label className="flex min-w-0 flex-1 cursor-pointer items-center gap-2 text-sm">
          <input type="checkbox" className="shrink-0" disabled={busy} checked={isSelected} onChange={() => toggle(repository.key)} />
          <span className="min-w-0 truncate" title={repository.fullName}>{displayLabel}</span>
          {repository.locked && <span className="min-w-0 truncate text-xs text-muted-foreground">{repository.locked}</span>}
        </label>
        {isSelected && <label
          className="inline-flex shrink-0 items-center gap-1 rounded-md border border-border bg-surface-control px-2 py-0.5 text-xs text-muted-foreground focus-within:border-stroke-strong focus-within:text-foreground"
          onClick={event => event.stopPropagation()}
        >
          <GitBranch className="size-3 shrink-0" aria-hidden />
          <input
            type="text"
            aria-label={`${repositoryLabel(repository.fullName)} base branch`}
            required
            maxLength={255}
            disabled={busy}
            value={branch(repository)}
            onChange={event => setBranches(current => ({ ...current, [repository.key]: event.target.value }))}
            className="w-20 min-w-0 bg-transparent font-mono text-xs text-foreground outline-none disabled:cursor-not-allowed disabled:opacity-50"
          />
        </label>}
      </div>;
    };
    return <form className="grid min-w-0 border-t border-border text-sm" onSubmit={event => { event.preventDefault(); submit(); }}>
      {repositories.length > 8 && <div className="px-3.5 pt-2.5">
        <Input type="search" aria-label="Filter repositories" placeholder="Filter repositories…" disabled={busy}
          value={query} onChange={event => setQuery(event.target.value)}
          onKeyDown={event => { if (event.key === 'Enter') event.preventDefault(); }} />
      </div>}
      <fieldset className="m-0 grid max-h-64 min-w-0 gap-0.5 overflow-auto border-0 px-2 py-2">
        <legend className="sr-only">{legend}</legend>
        {trimmedQuery && visible.length === 0
          ? <p role="status" className="m-0 px-1.5 py-2 text-xs text-muted-foreground">No repositories match “{query.trim()}”.</p>
          : grouped
            ? groups.map(group => <div key={group.owner} role="group" aria-label={group.owner} className="grid gap-0.5 pt-2 first:pt-0">
                <p className="m-0 px-1.5 py-0.5 text-xs font-medium text-muted-foreground">{group.owner}</p>
                {group.items.map(renderEmbeddedRepository)}
              </div>)
            : visible.map(renderEmbeddedRepository)}
      </fieldset>
      {replaceNotice && <div className="px-3.5 pb-2">
        <p role="status" className="m-0 rounded-md border border-amber-500/30 bg-amber-500/10 px-2.5 py-1.5 text-xs text-amber-800 dark:text-amber-300">{replaceNotice}</p>
      </div>}
      {notes && <div className="px-3.5 pb-2">{notes}</div>}
      <div className="flex flex-wrap items-center justify-between gap-2 border-t border-border bg-muted/20 px-3.5 py-2.5">
        {footerStart && <div className="flex flex-wrap items-center gap-3 text-xs text-muted-foreground">{footerStart}</div>}
        <div className="ml-auto flex items-center gap-1.5">
          {onCancel && <Button size="sm" variant="ghost" type="button" disabled={busy} onClick={() => { setReplaceNotice(''); onCancel(); }}>Cancel</Button>}
          <Button size="sm" type="submit" disabled={busy}>Save</Button>
        </div>
      </div>
    </form>;
  }
  const renderRepository = (repository: PickerRepository) => <div key={repository.key} className="grid gap-2 py-1">
    <label className="flex min-w-0 items-start gap-2 text-sm">
      <input type="checkbox" className="mt-0.5 shrink-0" disabled={busy} checked={chosen.includes(repository.key)} onChange={() => toggle(repository.key)} />
      <span className="min-w-0 break-words" title={repository.fullName}>{repositoryLabel(repository.fullName)}</span>
      {repository.locked && <span className="shrink-0 text-xs text-muted-foreground">{repository.locked}</span>}
    </label>
    {chosen.includes(repository.key) && <Field label="Base branch">
      <Input aria-label={`${repositoryLabel(repository.fullName)} base branch`} required maxLength={255} disabled={busy}
        value={branch(repository)}
        onChange={event => setBranches(current => ({ ...current, [repository.key]: event.target.value }))} />
    </Field>}
  </div>;
  return <form className={formClass} onSubmit={event => { event.preventDefault(); submit(); }}>
    {repositories.length > 8 && <Input type="search" aria-label="Filter repositories" placeholder="Filter repositories…" disabled={busy}
      value={query} onChange={event => setQuery(event.target.value)}
      onKeyDown={event => { if (event.key === 'Enter') event.preventDefault(); }} />}
    <fieldset className="grid gap-1 max-h-64 overflow-auto">
      <legend className="sr-only">{legend}</legend>
      {trimmedQuery && visible.length === 0
        ? <p role="status" className="m-0 py-2 text-xs text-muted-foreground">No repositories match “{query.trim()}”.</p>
        : grouped
          ? groups.map(group => <div key={group.owner} role="group" aria-label={group.owner} className="grid gap-1 pt-2 first:pt-0">
              <p className="m-0 text-xs font-medium text-muted-foreground">{group.owner}</p>
              {group.items.map(renderRepository)}
            </div>)
          : visible.map(renderRepository)}
    </fieldset>
    {replaceNotice && <p role="status" className="m-0 rounded-md border border-amber-500/30 bg-amber-500/10 px-2.5 py-1.5 text-xs text-amber-800 dark:text-amber-300">{replaceNotice}</p>}
    {notes}
    <SettingsActions>
      <Button size="sm" type="submit" disabled={busy}>Save</Button>
      {onCancel && <Button size="sm" variant="ghost" type="button" onClick={() => { setReplaceNotice(''); onCancel(); }}>Cancel</Button>}
    </SettingsActions>
  </form>;
}
