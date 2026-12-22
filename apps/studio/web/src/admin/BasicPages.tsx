import { useEffect, useRef, useState, type FormEvent } from 'react';
import { useQueryClient } from '@tanstack/react-query';
import { Building2, Folder } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { PanelContentHeader } from '@/components/PanelContentHeader';
import { PanelAddAction } from '@/components/PanelAddAction';
import { DividedList } from '@/components/DividedList';
import { DetailRow } from '@/components/DetailRow';
import { SettingsStatus } from '@/components/SettingsSection';
import { Choice, FormActions, NameField, formClass, formValue } from './AdminControls';
import { pageTitles, type PageProps, type Project } from './admin-types';
import { useAdminForm } from './useAdminForm';

type BasicPage = 'units' | 'projects';
export function BasicPages({ page, data, base, busy, mutate }: PageProps & { page: BasicPage }) {
  const [adding, setAdding] = useState(false);
  const [connecting, setConnecting] = useState<string | null>(null);
  // The project as it was when the form opened, so a background reload can't hide someone else's rename.
  // `conflict`: the server said its version is out of date, so the form takes the next version the page shows, once.
  const [renaming, setRenaming] = useState<Project & { conflict?: boolean } | null>(null);
  const renamed = useRef('');
  const queryClient = useQueryClient();
  const form = useAdminForm(mutate);
  // Saving removes the form, so keyboard focus goes back to the project's Rename button.
  useEffect(() => {
    if (busy || renaming || !renamed.current) return;
    document.getElementById(renamed.current)?.focus();
    renamed.current = '';
  }, [busy, renaming]);
  useEffect(() => {
    if (!renaming?.conflict) return;
    const version = data.projects.find(project => project.id === renaming.id)?.version;
    if (version !== undefined && version !== renaming.version) setRenaming({ ...renaming, version, conflict: false });
  }, [data.projects, renaming]);
  async function rename(event: FormEvent<HTMLFormElement>, project: Project) {
    event.preventDefault();
    const name = formValue(new FormData(event.currentTarget), 'name');
    const saved = await form.submit(`${base}/projects/${project.id}`, { name, expectedVersion: renaming?.version }, { method: 'PUT',
      onConflict: () => setRenaming(current => current?.id === project.id ? { ...current, conflict: true } : current) });
    if (saved) { renamed.current = `rename-${project.id}`; setRenaming(null); }
    // Other pages keep project names too, and after a refusal this shows the current name.
    await queryClient.invalidateQueries();
  }
  const unitName = (id?: string | null) => id ? data.units.find(unit => unit.id === id)?.name ?? 'Removed business unit' : 'Organization';
  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const values = new FormData(event.currentTarget);
    const payload = page === 'units'
      ? { name: formValue(values, 'name'), parentId: formValue(values, 'parent') || null }
      : { name: formValue(values, 'name'), unitId: formValue(values, 'parent') || null, repositoryId: formValue(values, 'repository') || null };
    if (await form.submit(`${base}/${page}`, payload)) setAdding(false);
  }
  return <>
    <PanelContentHeader title={pageTitles[page]} actions={<PanelAddAction label={page === 'units' ? 'Add business unit' : 'Add project'} open={adding} disabled={busy} onToggle={() => { setAdding(!adding); setConnecting(null); setRenaming(null); form.clear(); }} />} />
    {adding && <form onSubmit={submit} className={formClass} aria-describedby={form.describedBy}>
      <fieldset disabled={busy} className="grid gap-4">
        <NameField />
        {data.units.length > 0 && <Choice label={page === 'units' ? 'Parent business unit' : 'Business unit'} name="parent" items={data.units} empty="Organization" disabled={busy} />}
        {page === 'projects' && (data.repositories || []).length > 0 && <Choice label="Repository" name="repository" items={data.repositories || []} empty="No repository" disabled={busy} />}
        {form.feedback}<FormActions busy={busy} label="Create" />
      </fieldset>
    </form>}
    {page === 'units' && <>
      {!data.units.length && <SettingsStatus label="No business units yet." />}
      <DividedList card>{data.units.map(unit => <DetailRow key={unit.id} icon={<Building2 size={16} />} title={unit.name} meta={unit.parent_id ? unitName(unit.parent_id) : undefined} />)}</DividedList>
    </>}
    {page === 'projects' && <>
      {data.repositoriesUnavailable && <p role="alert" className="text-sm text-destructive">Repository connections could not be loaded.</p>}
      {!data.projects.length && <SettingsStatus label="No projects yet." />}
      {/* As in the create form, the repository control appears only when there is a repository to pick. */}
      <DividedList card>{data.projects.map(project => <DetailRow key={project.id} icon={<Folder size={16} />} title={project.name} meta={[project.archived ? 'Archived' : '', project.unit_id ? unitName(project.unit_id) : '', project.repositoryName].filter(Boolean).join(' · ') || undefined} actions={<>
        {!project.executionConfigured && !project.archived && (data.repositories || []).length > 0 && <PanelAddAction label="Connect a repository" ariaLabel={`Connect a repository to ${project.name}`} open={connecting === project.id} disabled={busy} onToggle={() => { setConnecting(connecting === project.id ? null : project.id); setAdding(false); setRenaming(null); form.clear(); }} />}
        <Button id={`rename-${project.id}`} type="button" size="sm" variant="secondary" disabled={busy} aria-label={renaming?.id === project.id ? 'Cancel' : `Rename ${project.name}`} aria-expanded={renaming?.id === project.id} onClick={() => { setRenaming(renaming?.id === project.id ? null : project); setAdding(false); setConnecting(null); form.clear(); }}>{renaming?.id === project.id ? 'Cancel' : 'Rename'}</Button>
      </>}>
        {renaming?.id === project.id && <form className={formClass} aria-label={`Rename ${project.name}`} aria-describedby={['rename-note', form.describedBy].filter(Boolean).join(' ')} onSubmit={event => void rename(event, project)}><fieldset disabled={busy} className="grid gap-3"><NameField value={renaming.name} /><p id="rename-note" className="text-muted-foreground">Links to this project stay the same.</p>{form.feedback}<FormActions busy={busy} label="Save name" /></fieldset></form>}
        {connecting === project.id && <form className={formClass} aria-describedby={form.describedBy} onSubmit={async event => { event.preventDefault(); const values = new FormData(event.currentTarget); if (await form.submit(`${base}/projects/${project.id}/connection`, { repositoryId: formValue(values, 'repository') })) setConnecting(null); }}><fieldset disabled={busy} className="grid gap-3"><Choice label="Repository" name="repository" items={data.repositories || []} />{form.feedback}<FormActions busy={busy} label="Connect repository" /></fieldset></form>}
      </DetailRow>)}</DividedList>
    </>}
  </>;
}
