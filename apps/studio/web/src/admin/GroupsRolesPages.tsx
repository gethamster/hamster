import { useId, useState, type FormEvent } from 'react';
import { Checkbox } from '@/components/ui/checkbox';
import { Shield, Users, UserRound } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { PanelContentHeader } from '@/components/PanelContentHeader';
import { PanelAddAction } from '@/components/PanelAddAction';
import { DividedList } from '@/components/DividedList';
import { DetailRow } from '@/components/DetailRow';
import { ListRow } from '@/components/ListRow';
import { SettingsRow, SettingsSection, SettingsStatus } from '@/components/SettingsSection';
import { Choice, FormActions, NameField, formClass, formValue } from './AdminControls';
import { BackButton } from '@/components/BackButton';
import { useAdminForm } from './useAdminForm';
import { actionLabels, adminOnlyActions, personLabel, permissions, tierSummary, type PageProps, type Role } from './admin-types';

export function GroupsPage({ data, base, busy, mutate }: PageProps) {
  const [adding, setAdding] = useState(false);
  const form = useAdminForm(mutate);
  const [selected, setSelected] = useState<string | null>(null);
  const [addingMember, setAddingMember] = useState(false);
  const group = data.groups.find(item => item.id === selected);
  const members = group?.members || [];
  const available = data.members.filter(person => person.active && person.kind !== 'guest' && !members.some(member => member.id === person.id));
  async function create(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const values = new FormData(event.currentTarget);
    if (await form.submit(`${base}/groups`, { name: formValue(values, 'name') })) setAdding(false);
  }
  async function addMember(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const values = new FormData(event.currentTarget);
    if (group && await form.submit(`${base}/groups/${group.id}/members`, { userId: formValue(values, 'person'), remove: false })) setAddingMember(false);
  }
  return <>
    {!group && <PanelContentHeader title="Groups" actions={ <PanelAddAction label="Add group" open={adding} disabled={busy} onToggle={() => { setAdding(!adding); form.clear(); }} />} />}
    {adding && !group && <form onSubmit={create} className={formClass} aria-describedby={form.describedBy}><fieldset disabled={busy} className="grid gap-4"><NameField />{form.feedback}<FormActions busy={busy} label="Create" /></fieldset></form>}
    {!group && <>
      {!data.groups.length && <SettingsStatus label="No groups yet." />}
      <DividedList as="div" card>{data.groups.map(item => <ListRow key={item.id} icon={<Users size={16} />} title={item.name} onClick={() => { setSelected(item.id); setAdding(false); setAddingMember(false); form.clear(); }} />)}</DividedList>
    </>}
    {group && <section className="grid gap-5">
      <PanelContentHeader title={<><BackButton label="Back to groups" onClick={() => { setSelected(null); form.clear(); }} /><h2 className="panel-title-typography m-0">{group.name}</h2></>} actions={<PanelAddAction label="Add person" open={addingMember} disabled={busy} onToggle={() => { setAddingMember(!addingMember); form.clear(); }} />} />
      {addingMember && (available.length ? <form onSubmit={addMember} className={formClass} aria-describedby={form.describedBy}><fieldset disabled={busy} className="grid gap-4"><Choice label="Person" name="person" items={available.map(person => ({ id: person.id, name: personLabel(person) }))} disabled={busy} />{form.feedback}<FormActions busy={busy} label="Add" /></fieldset></form> : <SettingsStatus label="No other active members are available." />)}
      {!members.length && <SettingsStatus label="No people in this group." />}
      <DividedList card>{members.map(person => <DetailRow key={person.id} icon={<UserRound size={16} />} title={person.name} meta={[person.email, !person.active && 'Suspended'].filter(Boolean).join(' · ') || undefined} actions={<Button size="sm" variant="secondary" disabled={busy} aria-label={`Remove ${person.name} from ${group.name}`} onClick={() => void mutate(`${base}/groups/${group.id}/members`, { userId: person.id, remove: true }, { toastId: 'admin:remove-group-member' })}>Remove</Button>} />)}</DividedList>
    </section>}
  </>;
}

export function RolesPage({ data, base, busy, mutate }: PageProps) {
  const [editing, setEditing] = useState<Role | 'new' | null>(null);
  const role = editing && editing !== 'new' ? editing : null;
  const [validation, setValidation] = useState('');
  const validationId = useId();
  const form = useAdminForm(mutate);
  // Admin rights come only from the Admin role, so a custom role does not offer them.
  const customActions = data.actions.filter(action => !adminOnlyActions.includes(action));
  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const values = new FormData(event.currentTarget);
    const actions = values.getAll('actions').map(String);
    if (!actions.length) { setValidation('Select at least one permission.'); return; }
    setValidation('');
    if (await form.submit(role ? `${base}/roles/${role.id}` : `${base}/roles`, { name: formValue(values, 'name'), actions }, { method: role ? 'PUT' : 'POST' })) setEditing(null);
  }
  return <>
    <PanelContentHeader title="Roles" />
    {!!data.tiers?.length && <SettingsSection label="Default roles" description="A role set on a project replaces the workspace role there.">
      <DividedList card>{(data.tiers ?? []).map(tier => <DetailRow key={tier.id} icon={<Shield size={16} />} title={tier.name} meta={tierSummary(tier.tier)} />)}</DividedList>
    </SettingsSection>}
    <SettingsSection label="Custom roles" description="A custom role adds permissions. It cannot manage access or the workspace." actions={<PanelAddAction label="Add custom role" open={!!editing} disabled={busy} onToggle={() => { setEditing(editing ? null : 'new'); setValidation(''); form.clear(); }} />}>
      {editing && <form onSubmit={submit} className={formClass} aria-describedby={form.describedBy} key={role?.id || 'new'}>
        <fieldset disabled={busy} className="grid gap-4">
          {role && <h4 className="text-sm font-medium">Edit {role.name}</h4>}
          <NameField value={role?.name} />
          <SettingsRow label="Permissions" control={<fieldset className="grid gap-3 sm:grid-cols-2" aria-describedby={validation ? validationId : undefined} aria-invalid={!!validation || undefined}><legend className="sr-only">Permissions</legend>{customActions.map(action => <label key={action} className="flex items-center gap-2 text-sm"><Checkbox name="actions" value={action} defaultChecked={role?.actions.includes(action)} />{actionLabels[action] || action}</label>)}</fieldset>} />
          {role && <p className="text-sm text-muted-foreground">Permission changes apply to everyone with this role. To add permissions to an assigned role, create a new role.</p>}
          {validation && <p id={validationId} role="alert" className="text-sm text-destructive">{validation}</p>}
          {form.feedback}<FormActions busy={busy} label={role ? 'Save' : 'Create'} />
        </fieldset>
      </form>}
      {!data.roles.length && <SettingsStatus label="No custom roles yet." />}
      <DividedList card>{data.roles.map(item => <DetailRow key={item.id} icon={<Shield size={16} />} title={item.name} meta={permissions(item.actions)} actions={item.builtin ? <span className="text-xs text-muted-foreground">Built-in</span> : <Button size="sm" variant="secondary" disabled={busy} onClick={() => { setEditing(item); setValidation(''); form.clear(); }}>Edit</Button>} />)}</DividedList>
    </SettingsSection>
  </>;
}
