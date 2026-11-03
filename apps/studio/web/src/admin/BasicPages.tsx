import { useState, type FormEvent } from 'react';
import { Building2, Folder, UserRound } from 'lucide-react';
import { useAuth } from '@/auth/AuthBoundary';
import { Button } from '@/components/ui/button';
import { PanelContentHeader } from '@/components/PanelContentHeader';
import { PanelAddAction } from '@/components/PanelAddAction';
import { DividedList } from '@/components/DividedList';
import { DetailRow } from '@/components/DetailRow';
import { Choice, Empty, FormActions, NameField, formClass, formValue } from './AdminControls';
import { pageTitles, type PageProps } from './admin-types';

type BasicPage = 'people' | 'units' | 'projects';
export function BasicPages({ page, data, base, busy, mutate }: PageProps & { page: BasicPage }) {
  const { session } = useAuth();
  const [adding, setAdding] = useState(false);
  const [connecting, setConnecting] = useState<string | null>(null);
  const [confirmSuspend, setConfirmSuspend] = useState<string | null>(null);
  const unitName = (id?: string | null) => id ? data.units.find(unit => unit.id === id)?.name ?? 'Removed business unit' : 'Organization';
  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const values = new FormData(event.currentTarget);
    const payload = page === 'units'
      ? { name: formValue(values, 'name'), parentId: formValue(values, 'parent') || null }
      : { name: formValue(values, 'name'), unitId: formValue(values, 'parent') || null, repositoryId: formValue(values, 'repository') || null };
    if (await mutate(`${base}/${page}`, payload)) setAdding(false);
  }
  return <>
    <PanelContentHeader title={pageTitles[page]} actions={page !== 'people' && <PanelAddAction label={page === 'units' ? 'Add business unit' : 'Add project'} open={adding} disabled={busy} onToggle={() => setAdding(!adding)} />} />
    {adding && <form onSubmit={submit} className={formClass}>
      <fieldset disabled={busy} className="grid gap-4">
        <NameField />
        {data.units.length > 0 && <Choice label={page === 'units' ? 'Parent business unit' : 'Business unit'} name="parent" items={data.units} empty="Organization" />}
        {page === 'projects' && (data.repositories || []).length > 0 && <Choice label="Repository" name="repository" items={data.repositories || []} empty="No repository" />}
        <FormActions busy={busy} label={page === 'units' ? 'Create business unit' : 'Create project'} />
      </fieldset>
    </form>}
    {page === 'people' && <>
      {!data.members.length && <Empty>No people in this organization.</Empty>}
      <DividedList card>{data.members.map(person => <DetailRow key={person.id} icon={<UserRound size={16} />} title={person.name}
        meta={<>{person.email && <span>{person.email} · </span>}{person.active ? (person.kind === 'guest' ? 'Guest' : 'Member') : 'Suspended'}{person.id === session.user.id && ' · You'}</>}
        actions={person.active ? (person.id !== session.user.id && <Button size="sm" variant="ghost" disabled={busy} aria-label={`Suspend ${person.name}`} onClick={() => setConfirmSuspend(confirmSuspend === person.id ? null : person.id)}>Suspend</Button>) : <Button size="sm" variant="secondary" disabled={busy} aria-label={`Restore ${person.name}`} onClick={() => void mutate(`${base}/members/${person.id}`, { active: true })}>Restore</Button>}>
        {confirmSuspend === person.id && <div className="grid gap-3">
          <p className="text-sm">Suspend {person.name}’s access to this organization?</p>
          <div className="flex gap-2"><Button size="sm" variant="destructive" disabled={busy} onClick={async () => { if (await mutate(`${base}/members/${person.id}`, { active: false })) setConfirmSuspend(null); }}>Suspend access</Button><Button size="sm" variant="ghost" disabled={busy} onClick={() => setConfirmSuspend(null)}>Cancel</Button></div>
        </div>}
      </DetailRow>)}</DividedList>
    </>}
    {page === 'units' && <>
      {!data.units.length && <Empty>No business units yet.</Empty>}
      <DividedList card>{data.units.map(unit => <DetailRow key={unit.id} icon={<Building2 size={16} />} title={unit.name} meta={`Within ${unitName(unit.parent_id)}`} />)}</DividedList>
    </>}
    {page === 'projects' && <>
      {data.repositoriesUnavailable && <p role="alert" className="text-sm text-destructive">Repository connections could not be loaded.</p>}
      {!data.projects.length && <Empty>No projects yet.</Empty>}
      {/* As in the create form, the repository control appears only when there is a repository to pick. */}
      <DividedList card>{data.projects.map(project => <DetailRow key={project.id} icon={<Folder size={16} />} title={project.name} meta={<>{unitName(project.unit_id)}{project.repositoryName ? ` · ${project.repositoryName}` : !project.executionConfigured && !data.repositoriesUnavailable && !(data.repositories || []).length ? ' · No repositories' : ''}</>} actions={!project.executionConfigured && (data.repositories || []).length > 0 && <Button size="sm" variant="ghost" disabled={busy} aria-label={connecting === project.id ? undefined : `Connect a repository to ${project.name}`} onClick={() => setConnecting(connecting === project.id ? null : project.id)}>{connecting === project.id ? 'Cancel' : 'Connect repository'}</Button>}>
        {connecting === project.id && <form className="grid gap-3" onSubmit={async event => { event.preventDefault(); const values = new FormData(event.currentTarget); if (await mutate(`${base}/projects/${project.id}/connection`, { repositoryId: formValue(values, 'repository') })) setConnecting(null); }}><fieldset disabled={busy} className="grid gap-3"><Choice label="Repository" name="repository" items={data.repositories || []} /><FormActions busy={busy} label="Connect repository" /></fieldset></form>}
      </DetailRow>)}</DividedList>
    </>}
  </>;
}
