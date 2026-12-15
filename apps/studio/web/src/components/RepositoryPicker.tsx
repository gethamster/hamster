import { Check, ChevronDown, GitBranch, Loader2 } from 'lucide-react';
import { cn } from 'cn';
import { SettingsActions } from './SettingsSection';
import { repositoryLabel, repositoryShortLabel } from '../repository-label.mjs';
import { useEffect, useId, useLayoutEffect, useRef, useState, type ReactNode } from 'react';
import { createPortal } from 'react-dom';
import { Field, formClass } from '../admin/AdminControls';
import { Button } from './ui/button';
import { Input } from './ui/input';

/** `locked`: selected and bound to someone else, so this person cannot choose it again; its base branch can still change and it can still be removed. Says why. */
export type PickerRepository = { key: string; fullName: string; defaultBranch: string; locked?: string };
export type PickedRepository = { key: string; branch: string };
export type RepositoryBranchList = { branches: string[]; defaultBranch?: string; empty?: boolean };

type BranchCacheEntry =
  | { status: 'loading' }
  | { status: 'loaded'; branches: string[]; defaultBranch?: string; empty?: boolean }
  | { status: 'error' };

function repositoryOwner(fullName: string) {
  const slash = fullName.indexOf('/');
  return slash > 0 ? fullName.slice(0, slash) : '';
}

function BranchCombobox({
  ariaLabel,
  value,
  defaultBranch,
  disabled,
  embedded,
  hasLoader,
  entry,
  onActivate,
  onChange,
}: {
  ariaLabel: string;
  value: string;
  defaultBranch: string;
  disabled: boolean;
  embedded: boolean;
  hasLoader: boolean;
  entry?: BranchCacheEntry;
  onActivate: () => void;
  onChange: (next: string) => void;
}) {
  const listboxId = useId();
  const anchorRef = useRef<HTMLDivElement | null>(null);
  const inputRef = useRef<HTMLInputElement | null>(null);
  const [open, setOpen] = useState(false);
  const [filtering, setFiltering] = useState(false);
  const [highlighted, setHighlighted] = useState(-1);
  const [position, setPosition] = useState<{ top?: number; bottom?: number; left: number; width: number } | null>(null);

  const allBranches = entry?.status === 'loaded' ? entry.branches : [];
  const effectiveDefault = (entry?.status === 'loaded' && entry.defaultBranch) || defaultBranch;
  const query = value.trim().toLowerCase();
  const filtered = filtering && query
    ? allBranches.filter(name => name.toLowerCase().includes(query))
    : allBranches;

  const updatePosition = () => {
    const anchor = anchorRef.current;
    if (!anchor) return;
    const rect = anchor.getBoundingClientRect();
    const minWidth = embedded ? 200 : 220;
    const width = Math.min(Math.max(rect.width, minWidth), Math.max(160, window.innerWidth - 16));
    const preferredLeft = embedded ? rect.right - width : rect.left;
    const left = Math.max(8, Math.min(preferredLeft, window.innerWidth - width - 8));
    const spaceBelow = window.innerHeight - rect.bottom;
    const openAbove = spaceBelow < 180 && rect.top > spaceBelow;
    setPosition(openAbove
      ? { bottom: window.innerHeight - rect.top + 4, left, width }
      : { top: rect.bottom + 4, left, width });
  };

  useLayoutEffect(() => {
    if (!open) return;
    updatePosition();
    const onScrollOrResize = () => updatePosition();
    window.addEventListener('scroll', onScrollOrResize, true);
    window.addEventListener('resize', onScrollOrResize);
    return () => {
      window.removeEventListener('scroll', onScrollOrResize, true);
      window.removeEventListener('resize', onScrollOrResize);
    };
  }, [open, embedded]);

  useEffect(() => {
    if (disabled && open) setOpen(false);
  }, [disabled, open]);

  function openDropdown() {
    if (!hasLoader || disabled) return;
    onActivate();
    setOpen(true);
    setFiltering(false);
    setHighlighted(-1);
  }

  function closeDropdown() {
    setOpen(false);
    setFiltering(false);
    setHighlighted(-1);
  }

  function selectBranch(name: string) {
    onChange(name);
    closeDropdown();
  }

  function handleKeyDown(event: React.KeyboardEvent<HTMLInputElement>) {
    if (!hasLoader) return;
    if (event.key === 'ArrowDown') {
      event.preventDefault();
      if (!open) {
        openDropdown();
        return;
      }
      if (filtered.length > 0) {
        setHighlighted(current => (current + 1) % filtered.length);
      }
    } else if (event.key === 'ArrowUp') {
      event.preventDefault();
      if (!open) {
        openDropdown();
        return;
      }
      if (filtered.length > 0) {
        setHighlighted(current => (current <= 0 ? filtered.length - 1 : current - 1));
      }
    } else if (event.key === 'Enter' && open && highlighted >= 0 && highlighted < filtered.length) {
      event.preventDefault();
      selectBranch(filtered[highlighted]);
    } else if (event.key === 'Escape' && open) {
      event.preventDefault();
      event.stopPropagation();
      closeDropdown();
    } else if (event.key === 'Tab' && open) {
      closeDropdown();
    }
  }

  const activeDescendant = open && highlighted >= 0 && highlighted < filtered.length
    ? `${listboxId}-opt-${highlighted}`
    : undefined;

  const comboboxAttrs = hasLoader
    ? {
        role: 'combobox' as const,
        'aria-expanded': open,
        'aria-controls': open ? listboxId : undefined,
        'aria-autocomplete': 'list' as const,
        'aria-activedescendant': activeDescendant,
      }
    : {};

  const dropdown = hasLoader && open && position && typeof document !== 'undefined'
    ? createPortal(
        <div
          id={listboxId}
          role="listbox"
          aria-label={`${ariaLabel} options`}
          style={{
            position: 'fixed',
            top: position.top,
            bottom: position.bottom,
            left: position.left,
            width: position.width,
          }}
          className="z-50 max-h-52 overflow-auto rounded-lg bg-popover p-1 text-xs text-popover-foreground shadow-md ring-1 ring-foreground/10"
          onMouseDown={event => { event.preventDefault(); event.stopPropagation(); }}
          onClick={event => event.stopPropagation()}
        >
          {entry?.status === 'loading' && (
            <div className="flex items-center gap-1.5 px-2 py-1.5 text-muted-foreground">
              <Loader2 className="size-3 shrink-0 animate-spin" aria-hidden />
              <span>Loading branches…</span>
            </div>
          )}
          {entry?.status === 'error' && (
            <div className="px-2 py-1.5 text-muted-foreground">
              Couldn’t load branches. Type a branch name.
            </div>
          )}
          {entry?.status === 'loaded' && entry.empty && (
            <div className="px-2 py-1.5 text-muted-foreground">
              Empty repository — default branch will be created on save.
            </div>
          )}
          {entry?.status === 'loaded' && !entry.empty && filtered.length === 0 && (
            <div className="px-2 py-1.5 text-muted-foreground">
              No matching branches. Press Save to use “{value.trim()}”.
            </div>
          )}
          {entry?.status === 'loaded' && filtered.map((name, index) => {
            const isCurrent = name === value;
            const isHighlighted = index === highlighted;
            const isDefault = name === effectiveDefault;
            return (
              <div
                key={name}
                id={`${listboxId}-opt-${index}`}
                role="option"
                aria-selected={isCurrent}
                onMouseEnter={() => setHighlighted(index)}
                onClick={event => { event.stopPropagation(); selectBranch(name); }}
                className={cn(
                  'flex cursor-pointer items-center justify-between gap-2 rounded-md px-2 py-1.5 font-mono text-xs transition-colors',
                  isHighlighted ? 'bg-accent text-accent-foreground' : 'hover:bg-accent/60',
                )}
              >
                <span className="flex min-w-0 items-center gap-1.5 truncate">
                  <Check className={cn('size-3 shrink-0', isCurrent ? 'opacity-100' : 'opacity-0')} aria-hidden />
                  <span className="truncate">{name}</span>
                </span>
                {isDefault && (
                  <span className="shrink-0 rounded bg-muted px-1.5 py-0.5 font-sans text-xs font-medium text-muted-foreground">
                    default
                  </span>
                )}
              </div>
            );
          })}
        </div>,
        document.body,
      )
    : null;

  if (embedded) {
    return (
      <div ref={anchorRef} className="inline-flex shrink-0" onClick={event => event.stopPropagation()}>
        <label
          className="inline-flex shrink-0 items-center gap-1 rounded-md border border-border bg-surface-control px-2 py-0.5 text-xs text-muted-foreground focus-within:border-stroke-strong focus-within:text-foreground"
          onClick={event => event.stopPropagation()}
        >
          <GitBranch className="size-3 shrink-0" aria-hidden />
          <input
            ref={inputRef}
            type="text"
            aria-label={ariaLabel}
            {...comboboxAttrs}
            required
            maxLength={255}
            disabled={disabled}
            value={value}
            onFocus={openDropdown}
            onClick={event => { event.stopPropagation(); if (!open) openDropdown(); }}
            onBlur={closeDropdown}
            onKeyDown={handleKeyDown}
            onChange={event => {
              onChange(event.target.value);
              if (hasLoader) {
                setFiltering(true);
                setHighlighted(-1);
                if (!open) setOpen(true);
              }
            }}
            className="w-24 min-w-0 bg-transparent font-mono text-xs text-foreground outline-none disabled:cursor-not-allowed disabled:opacity-50"
          />
          {hasLoader && (entry?.status === 'loading'
            ? <Loader2 className="size-3 shrink-0 animate-spin opacity-70" aria-hidden />
            : <ChevronDown className="size-3 shrink-0 opacity-60" aria-hidden />)}
        </label>
        {dropdown}
      </div>
    );
  }

  return (
    <div ref={anchorRef} className="relative" onClick={event => event.stopPropagation()}>
      <Input
        ref={inputRef}
        aria-label={ariaLabel}
        {...comboboxAttrs}
        required
        maxLength={255}
        disabled={disabled}
        value={value}
        onFocus={openDropdown}
        onClick={event => { event.stopPropagation(); if (!open) openDropdown(); }}
        onBlur={closeDropdown}
        onKeyDown={handleKeyDown}
        onChange={event => {
          onChange(event.target.value);
          if (hasLoader) {
            setFiltering(true);
            setHighlighted(-1);
            if (!open) setOpen(true);
          }
        }}
        className={hasLoader ? 'pr-7 font-mono text-xs' : undefined}
      />
      {hasLoader && (
        <span className="pointer-events-none absolute inset-y-0 right-2 flex items-center text-muted-foreground">
          {entry?.status === 'loading'
            ? <Loader2 className="size-3.5 animate-spin" aria-hidden />
            : <ChevronDown className="size-3.5 opacity-60" aria-hidden />}
        </span>
      )}
      {dropdown}
    </div>
  );
}

/**
 * The project repository chooser shared by every source provider: a list of
 * repositories, each with its base branch once chosen. `compatible` limits
 * which repositories can be combined (one GitHub account). `embedded` renders
 * flush inside a parent card with inline branch pills and a single footer bar.
 */
export function RepositoryPicker({ legend, repositories, initial, compatible, busy, notes, embedded = false, footerStart, loadBranches, onSave, onCancel }: {
  legend: string;
  repositories: PickerRepository[];
  initial: PickedRepository[];
  compatible?: (chosen: string, next: string) => boolean;
  busy: boolean;
  notes?: ReactNode;
  embedded?: boolean;
  footerStart?: ReactNode;
  loadBranches?: (key: string) => Promise<RepositoryBranchList>;
  onSave: (chosen: PickedRepository[]) => void;
  onCancel?: () => void;
}) {
  const [chosen, setChosen] = useState<string[]>(() => initial.map(item => item.key));
  const [branches, setBranches] = useState<Record<string, string>>(() => Object.fromEntries(initial.map(item => [item.key, item.branch])));
  const [branchCache, setBranchCache] = useState<Record<string, BranchCacheEntry>>({});
  const branchRequests = useRef<Set<string>>(new Set());
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);
  const [query, setQuery] = useState('');
  const [replaceNotice, setReplaceNotice] = useState('');
  const branch = (repository: PickerRepository) => branches[repository.key] ?? repository.defaultBranch;

  function ensureBranchesLoaded(key: string) {
    if (!loadBranches) return;
    if (branchRequests.current.has(key)) return;
    branchRequests.current.add(key);
    setBranchCache(current => ({ ...current, [key]: { status: 'loading' } }));
    loadBranches(key).then(
      result => {
        if (!mounted.current) return;
        setBranchCache(current => ({
          ...current,
          [key]: {
            status: 'loaded',
            branches: Array.isArray(result?.branches) ? result.branches : [],
            defaultBranch: result?.defaultBranch,
            empty: Boolean(result?.empty),
          },
        }));
      },
      () => {
        branchRequests.current.delete(key);
        if (!mounted.current) return;
        setBranchCache(current => ({ ...current, [key]: { status: 'error' } }));
      },
    );
  }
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
        {isSelected && <BranchCombobox
          ariaLabel={`${repositoryLabel(repository.fullName)} base branch`}
          value={branch(repository)}
          defaultBranch={repository.defaultBranch}
          disabled={busy}
          embedded
          hasLoader={Boolean(loadBranches)}
          entry={branchCache[repository.key]}
          onActivate={() => ensureBranchesLoaded(repository.key)}
          onChange={next => setBranches(current => ({ ...current, [repository.key]: next }))}
        />}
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
      <BranchCombobox
        ariaLabel={`${repositoryLabel(repository.fullName)} base branch`}
        value={branch(repository)}
        defaultBranch={repository.defaultBranch}
        disabled={busy}
        embedded={false}
        hasLoader={Boolean(loadBranches)}
        entry={branchCache[repository.key]}
        onActivate={() => ensureBranchesLoaded(repository.key)}
        onChange={next => setBranches(current => ({ ...current, [repository.key]: next }))}
      />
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
