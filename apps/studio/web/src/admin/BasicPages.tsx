import { useState, type FormEvent } from 'react';
import { Building2, Folder } from 'lucide-react';
import { PanelContentHeader } from '@/components/PanelContentHeader';
import { PanelAddAction } from '@/components/PanelAddAction';
import { DividedList } from '@/components/DividedList';
import { DetailRow } from '@/components/DetailRow';
import { SettingsStatus } from '@/components/SettingsSection';
import { Choice, FormActions, NameField, formClass, formValue } from './AdminControls';
import { pageTitles, type PageProps } from './admin-types';
import { useAdminForm } from './useAdminForm';

type BasicPage = 'units' | 'projects';
export function BasicPages({ page, data, base, busy, mutate }: PageProps & { page: BasicPage }) {
  const [adding, setAdding] = useState(false);
  const [connecting, setConnecting] = useState<string | null>(null);
  const form = useAdminForm(mutate);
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
    <PanelContentHeader title={pageTitles[page]} actions={<PanelAddAction label={page === 'units' ? 'Add business unit' : 'Add project'} open={adding} disabled={busy} onToggle={() => { setAdding(!adding); setConnecting(null); form.clear(); }} />} />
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
      <DividedList card>{data.projects.map(project => <DetailRow key={project.id} icon={<Folder size={16} />} title={project.name} meta={[project.unit_id ? unitName(project.unit_id) : '', project.repositoryName].filter(Boolean).join(' · ') || undefined} actions={!project.executionConfigured && (data.repositories || []).length > 0 && <PanelAddAction label="Connect a repository" ariaLabel={`Connect a repository to ${project.name}`} open={connecting === project.id} disabled={busy} onToggle={() => { setConnecting(connecting === project.id ? null : project.id); setAdding(false); form.clear(); }} />}>
        {connecting === project.id && <form className={formClass} aria-describedby={form.describedBy} onSubmit={async event => { event.preventDefault(); const values = new FormData(event.currentTarget); if (await form.submit(`${base}/projects/${project.id}/connection`, { repositoryId: formValue(values, 'repository') })) setConnecting(null); }}><fieldset disabled={busy} className="grid gap-3"><Choice label="Repository" name="repository" items={data.repositories || []} />{form.feedback}<FormActions busy={busy} label="Connect repository" /></fieldset></form>}
      </DetailRow>)}</DividedList>
    </>}
  </>;
}
