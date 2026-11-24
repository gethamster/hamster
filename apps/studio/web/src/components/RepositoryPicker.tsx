import { SettingsActions } from './SettingsSection';
import { repositoryLabel } from '../repository-label.mjs';
import { useState, type ReactNode } from 'react';
import { Field, formClass } from '../admin/AdminControls';
import { Button } from './ui/button';
import { Input } from './ui/input';

/** `locked`: selected and bound to someone else, so this person cannot choose it again; its base branch can still change and it can still be removed. Says why. */
export type PickerRepository = { key: string; fullName: string; defaultBranch: string; locked?: string };
export type PickedRepository = { key: string; branch: string };

/**
 * The project repository chooser shared by every source provider: a list of
 * repositories, each with its base branch once chosen. `compatible` limits
 * which repositories can be combined (one GitHub account).
 */
export function RepositoryPicker({ legend, repositories, initial, compatible, busy, notes, onSave, onCancel }: {
  legend: string;
  repositories: PickerRepository[];
  initial: PickedRepository[];
  compatible?: (chosen: string, next: string) => boolean;
  busy: boolean;
  notes?: ReactNode;
  onSave: (chosen: PickedRepository[]) => void;
  onCancel: () => void;
}) {
  const [chosen, setChosen] = useState<string[]>(() => initial.map(item => item.key));
  const [branches, setBranches] = useState<Record<string, string>>(() => Object.fromEntries(initial.map(item => [item.key, item.branch])));
  const branch = (repository: PickerRepository) => branches[repository.key] ?? repository.defaultBranch;
  function toggle(key: string) {
    setChosen(current => {
      if (current.includes(key)) return current.filter(item => item !== key);
      return [...current.filter(item => !compatible || compatible(item, key)), key];
    });
  }
  function submit() {
    onSave(chosen.flatMap(key => {
      const repository = repositories.find(item => item.key === key);
      return repository ? [{ key, branch: branch(repository) }] : [];
    }));
  }
  return <form className={formClass} onSubmit={event => { event.preventDefault(); submit(); }}>
    <fieldset className="grid gap-1 max-h-64 overflow-auto">
      <legend className="sr-only">{legend}</legend>
      {repositories.map(repository => <div key={repository.key} className="grid gap-2 py-1">
        <label className="flex items-center gap-2 text-sm">
          <input type="checkbox" disabled={busy} checked={chosen.includes(repository.key)} onChange={() => toggle(repository.key)} />
          <span title={repository.fullName}>{repositoryLabel(repository.fullName)}</span>
          {repository.locked && <span className="text-xs text-muted-foreground">{repository.locked}</span>}
        </label>
        {chosen.includes(repository.key) && <Field label="Base branch">
          <Input aria-label={`${repositoryLabel(repository.fullName)} base branch`} required maxLength={255} disabled={busy}
            value={branch(repository)}
            onChange={event => setBranches(current => ({ ...current, [repository.key]: event.target.value }))} />
        </Field>}
      </div>)}
    </fieldset>
    {notes}
    <SettingsActions><Button size="sm" type="submit" disabled={busy}>Save</Button><Button size="sm" variant="ghost" type="button" onClick={onCancel}>Cancel</Button></SettingsActions>
  </form>;
}
