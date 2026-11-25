import { useState, type FormEvent } from 'react';
import { Checkbox } from '@/components/ui/checkbox';
import { Shield, Users, UserRound } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { PanelContentHeader } from '@/components/PanelContentHeader';
import { PanelAddAction } from '@/components/PanelAddAction';
import { DividedList } from '@/components/DividedList';
import { DetailRow } from '@/components/DetailRow';
import { ListRow } from '@/components/ListRow';
import { SettingsRow, SettingsStatus } from '@/components/SettingsSection';
import { Choice, FormActions, NameField, formClass, formValue } from './AdminControls';
import { actionLabels, adminOnlyActions, personLabel, permissions, tierSummary, type PageProps, type Role } from './admin-types';

export function GroupsPage({ data, base, busy, mutate }: PageProps) {
  const [adding, setAdding] = useState(false);
  const [selected, setSelected] = useState<string | null>(null);
  const [addingMember, setAddingMember] = useState(false);
  const group = data.groups.find(item => item.id === selected);
  const members = group?.members || [];
  const available = data.members.filter(person => person.active && person.kind !== 'guest' && !members.some(member => member.id === person.id));
  async function create(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const values = new FormData(event.currentTarget);
    if (await mutate(`${base}/groups`, { name: formValue(values, 'name') })) setAdding(false);
  }
  async function addMember(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const values = new FormData(event.currentTarget);
    if (group && await mutate(`${base}/groups/${group.id}/members`, { userId: formValue(values, 'person'), remove: false })) setAddingMember(false);
  }
  return <>
    <PanelContentHeader title="Groups" actions={!group && <PanelAddAction label="Add group" open={adding} disabled={busy} onToggle={() => setAdding(!adding)} />} />
    {adding && !group && <form onSubmit={create} className={formClass}><fieldset disabled={busy} className="grid gap-4"><NameField /><FormActions busy={busy} label="Create" /></fieldset></form>}
    {!group && <>
      {!data.groups.length && <SettingsStatus label="No groups yet." />}
      <DividedList as="div" card>{data.groups.map(item => <ListRow key={item.id} icon={<Users size={16} />} title={item.name} onClick={() => { setSelected(item.id); setAdding(false); setAddingMember(false); }} />)}</DividedList>
    </>}
    {group && <section className="grid gap-4">
      <Button variant="ghost" size="sm" className="justify-self-start" onClick={() => setSelected(null)}>Back to groups</Button>
      <PanelContentHeader title={group.name} actions={<PanelAddAction label="Add person" open={addingMember} disabled={busy || (!addingMember && !available.length)} onToggle={() => setAddingMember(!addingMember)} />} />
      {addingMember && <form onSubmit={addMember} className={formClass}><fieldset disabled={busy} className="grid gap-4"><Choice label="Person" name="person" items={available.map(person => ({ id: person.id, name: personLabel(person) }))} disabled={busy} /><FormActions busy={busy} label="Add" /></fieldset></form>}
      {!members.length && <SettingsStatus label="No people in this group." />}
      <DividedList card>{members.map(person => <DetailRow key={person.id} icon={<UserRound size={16} />} title={person.name} meta={[person.email, !person.active && 'Suspended'].filter(Boolean).join(' · ') || undefined} actions={<Button size="sm" variant="secondary" disabled={busy} aria-label={`Remove ${person.name} from ${group.name}`} onClick={() => void mutate(`${base}/groups/${group.id}/members`, { userId: person.id, remove: true }, { toastId: 'admin:remove-group-member' })}>Remove</Button>} />)}</DividedList>
    </section>}
  </>;
}

export function RolesPage({ data, base, busy, mutate }: PageProps) {
  const [editing, setEditing] = useState<Role | 'new' | null>(null);
  const role = editing && editing !== 'new' ? editing : null;
  const [validation, setValidation] = useState('');
  // Admin rights come only from the Admin role, so a custom role does not offer them.
  const customActions = data.actions.filter(action => !adminOnlyActions.includes(action));
  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const values = new FormData(event.currentTarget);
    const actions = values.getAll('actions').map(String);
    if (!actions.length) { setValidation('Select at least one permission.'); return; }
    setValidation('');
    if (await mutate(role ? `${base}/roles/${role.id}` : `${base}/roles`, { name: formValue(values, 'name'), actions }, { method: role ? 'PUT' : 'POST' })) setEditing(null);
  }
  return <>
    <PanelContentHeader title="Roles" />
    <section className="grid gap-3" aria-labelledby="default-roles-heading">
      <h3 id="default-roles-heading" className="text-sm font-medium">Default roles</h3>
      <p className="text-sm text-muted-foreground">Each person has one of these roles in the workspace. A role set on a project replaces it there.</p>
      <DividedList card>{(data.tiers ?? []).map(tier => <DetailRow key={tier.id} icon={<Shield size={16} />} title={tier.name} meta={tierSummary(tier.tier)} />)}</DividedList>
    </section>
    <section className="grid gap-3" aria-labelledby="custom-roles-heading">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <h3 id="custom-roles-heading" className="text-sm font-medium">Custom roles</h3>
        <PanelAddAction label="Add custom role" open={!!editing} disabled={busy} onToggle={() => { setEditing(editing ? null : 'new'); setValidation(''); }} />
      </div>
      <p className="text-sm text-muted-foreground">A custom role adds permissions to a person’s role. It cannot manage access or the workspace.</p>
      {editing && <form onSubmit={submit} className={formClass} key={role?.id || 'new'}>
        <fieldset disabled={busy} className="grid gap-4">
          {role && <h4 className="text-sm font-medium">Edit {role.name}</h4>}
          <NameField value={role?.name} />
          <SettingsRow label="Permissions" control={<fieldset className="grid gap-3 sm:grid-cols-2"><legend className="sr-only">Permissions</legend>{customActions.map(action => <label key={action} className="flex items-center gap-2 text-sm"><Checkbox name="actions" value={action} defaultChecked={role?.actions.includes(action)} />{actionLabels[action] || action}</label>)}</fieldset>} />
          {role && <p className="text-sm text-muted-foreground">Permission changes apply to everyone with this role. To add permissions to an assigned role, create a new role.</p>}
          {validation && <p role="alert" className="text-sm text-destructive">{validation}</p>}
          <FormActions busy={busy} label={role ? 'Save' : 'Create'} />
        </fieldset>
      </form>}
      {!data.roles.length && <SettingsStatus label="No custom roles yet." />}
      <DividedList card>{data.roles.map(item => <DetailRow key={item.id} icon={<Shield size={16} />} title={item.name} meta={permissions(item.actions)} actions={item.builtin ? <span className="text-xs text-muted-foreground">Built-in</span> : <Button size="sm" variant="secondary" disabled={busy} onClick={() => { setEditing(item); setValidation(''); }}>Edit</Button>} />)}</DividedList>
    </section>
  </>;
}
