import { useState, type ReactNode } from 'react';
import { Field, formClass } from '../admin/AdminControls';
import { Button } from './ui/button';
import { Input } from './ui/input';

export type PickerRepository = { key: string; fullName: string; defaultBranch: string };
export type PickedRepository = { key: string; branch: string };

/**
 * The project repository chooser shared by every source provider: a list of
 * repositories, each with its base branch once chosen. `multiple` providers
 * keep several; `compatible` limits which can be combined (one GitHub account).
 */
export function RepositoryPicker({ legend, repositories, initial, multiple, compatible, busy, notes, onSave, onCancel }: {
  legend: string;
  repositories: PickerRepository[];
  initial: PickedRepository[];
  multiple: boolean;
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
      if (!multiple) return [key];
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
          <input type={multiple ? 'checkbox' : 'radio'} name={multiple ? undefined : legend} disabled={busy} checked={chosen.includes(repository.key)} onChange={() => toggle(repository.key)} />
          <span>{repository.fullName}</span>
        </label>
        {chosen.includes(repository.key) && <Field label="Base branch">
          <Input aria-label={`${repository.fullName} base branch`} required maxLength={255} disabled={busy}
            value={branch(repository)}
            onChange={event => setBranches(current => ({ ...current, [repository.key]: event.target.value }))} />
        </Field>}
      </div>)}
    </fieldset>
    {notes}
    <p className="text-xs text-muted-foreground">New threads use this selection. Existing threads keep the repositories and base branches they first started with.</p>
    <div className="settings-form-actions"><Button size="sm" type="submit" disabled={busy || (!multiple && chosen.length === 0)}>Save</Button><Button size="sm" variant="ghost" type="button" onClick={onCancel}>Cancel</Button></div>
  </form>;
}
