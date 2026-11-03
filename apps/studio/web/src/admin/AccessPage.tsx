import { useEffect, useRef, useState, type FormEvent } from 'react';
import { Shield } from 'lucide-react';
import { isTransientError, request } from '@/api';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { SearchInput } from '@/components/SearchInput';
import { PanelContentHeader } from '@/components/PanelContentHeader';
import { PanelAddAction } from '@/components/PanelAddAction';
import { DividedList } from '@/components/DividedList';
import { DetailRow } from '@/components/DetailRow';
import { Choice, Empty, Field, FormActions, formClass, formValue } from './AdminControls';
import { kindLabels, personLabel, permissions, type Access, type PageProps, type Resource } from './admin-types';

const roleLabel = (name: string) => name.startsWith('Owner:') ? 'Owner' : name;
export function AccessPage({ data, base, busy, mutate }: PageProps) {
  const [selected, setSelected] = useState('');
  const [query, setQuery] = useState('');
  const [access, setAccess] = useState<Access | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState('');
  const [retryable, setRetryable] = useState(false);
  const [adding, setAdding] = useState(false);
  const [subjectType, setSubjectType] = useState('user');
  const [roleId, setRoleId] = useState('');
  const [effect, setEffect] = useState('allow');
  const [inheritance, setInheritance] = useState(false);
  const [moving, setMoving] = useState(false);
  const [copied, setCopied] = useState(false);
  const generation = useRef(0);
  const alive = useRef(true);
  const resources = data.resources || [];
  const current = access?.resource.id === selected ? access : null;
  const chosen = resources.find(resource => resource.id === selected);
  const role = data.roles.find(item => item.id === roleId);
  const visibleResources = resources.filter(resource => resource.id === selected || `${resource.name} ${kindLabels[resource.kind] || ''}`.toLowerCase().includes(query.toLowerCase()));
  const resourceLabel = (resource: Resource) => {
    const project = data.projects.find(item => item.id === resource.projectId);
    return `${resource.name} · ${kindLabels[resource.kind] || 'Resource'}${resource.context ? ` · ${resource.context}` : project && project.id !== resource.id ? ` · ${project.name}` : ''}`;
  };
  useEffect(() => {
    alive.current = true;
    return () => { alive.current = false; ++generation.current; };
  }, []);
  useEffect(() => {
    const controller = new AbortController();
    const version = ++generation.current;
    setAccess(null); setError(''); setAdding(false); setInheritance(false); setMoving(false); setCopied(false);
    if (!selected) { setLoading(false); return; }
    setLoading(true);
    void request<Access>(`${base}/resources/${selected}/access`, { signal: controller.signal }).then(value => {
      if (version === generation.current && alive.current) setAccess(value);
    }).catch(failure => {
      if (!controller.signal.aborted && version === generation.current && alive.current) { setError(failure.message); setRetryable(isTransientError(failure)); }
    }).finally(() => {
      if (version === generation.current && alive.current) setLoading(false);
    });
    return () => controller.abort();
  }, [base, selected]);
  async function reload() {
    const version = generation.current;
    try {
      const value = await request<Access>(`${base}/resources/${selected}/access`);
      if (version === generation.current && alive.current) { setAccess(value); setError(''); }
    } catch (failure) {
      if (version === generation.current && alive.current) { setError(failure instanceof Error ? failure.message : 'Access could not be loaded.'); setRetryable(isTransientError(failure)); }
    }
  }
  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const values = new FormData(event.currentTarget);
    const expiry = formValue(values, 'expiry');
    const success = await mutate(`${base}/grants`, {
      resourceId: selected, subjectType, subjectId: formValue(values, 'subject'), roleId: formValue(values, 'role'),
      effect, delegable: values.has('delegable'), expiresAt: expiry ? new Date(expiry).toISOString() : null,
    });
    if (success && alive.current) { setAdding(false); await reload(); }
  }
  async function changeInheritance() {
    if (current && await mutate(`${base}/resources/${selected}/access`, { private: !current.resource.private })) {
      if (alive.current) { setInheritance(false); await reload(); }
    }
  }
  const parentChoices = chosen ? resources.filter(resource => {
    if (resource.id === chosen.id) return false;
    if (chosen.kind === 'business_unit' || chosen.kind === 'project') return resource.kind === 'organization' || resource.kind === 'business_unit';
    return resource.projectId === chosen.projectId;
  }) : [];
  return <>
    <PanelContentHeader title="Access" actions={current && <PanelAddAction label="Add access" open={adding} disabled={busy} onToggle={() => { setAdding(!adding); setInheritance(false); setMoving(false); }} />} />
    {!resources.length ? <Empty>No resources available to inspect.</Empty> : <div className="grid gap-3">
      <SearchInput label="Search resources" value={query} onChange={setQuery} />
      <Choice label="Resource" items={visibleResources.map(resource => ({ id: resource.id, name: resourceLabel(resource) }))} value={selected} onValueChange={value => setSelected(value)} disabled={busy} empty="Choose a resource" />
    </div>}
    {loading && <p role="status" className="text-sm text-muted-foreground">Loading access…</p>}
    {error && <div role="alert" className="flex flex-wrap items-center gap-3 text-sm text-destructive"><p>{error}</p>{retryable && <Button size="sm" variant="secondary" onClick={() => void reload()}>Try again</Button>}</div>}
    {current && <>
      <section className="grid gap-3">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <h3 className="text-sm font-medium">{chosen?.name || current.resource.name || 'Selected resource'}</h3>
          {current.resource.kind === 'document' && <Button variant="ghost" size="sm" onClick={async () => {
            try { await navigator.clipboard.writeText(`${window.location.origin}/#document=${encodeURIComponent(selected)}`); if (alive.current) setCopied(true); }
            catch { if (alive.current) { setError('The document link could not be copied.'); setRetryable(false); } }
          }}>{copied ? 'Link copied' : 'Copy document link'}</Button>}
        </div>
        <p className="text-sm text-muted-foreground">Your permissions: {permissions(current.effectiveActions) || 'None'}</p>
        <div className="flex flex-wrap items-center gap-3 text-sm">
          <span>{current.resource.private ? 'Only direct access and participants' : 'Inherits access from its parent'}</span>
          <Button size="sm" variant="ghost" disabled={busy} onClick={() => { setInheritance(!inheritance); setAdding(false); }}>Change inheritance</Button>
        </div>
        {inheritance && <div className="grid gap-3 border-l-2 border-border pl-4">
          <p className="text-sm">{current.resource.private ? 'Allow permissions from parent resources? Parent denials continue to apply.' : 'Stop inheriting allowed permissions? Direct access and participants remain. Parent denials continue to apply.'}</p>
          <div className="flex flex-wrap gap-2"><Button size="sm" disabled={busy} onClick={() => void changeInheritance()}>{current.resource.private ? 'Enable inheritance' : 'Restrict inherited access'}</Button><Button variant="ghost" size="sm" disabled={busy} onClick={() => setInheritance(false)}>Cancel</Button></div>
        </div>}
        {chosen && chosen.kind !== 'organization' && <div className="flex flex-wrap items-center gap-3 text-sm">
          <span>Parent: {resources.find(resource => resource.id === current.resource.parentId)?.name || 'Parent resource'}</span>
          <Button size="sm" variant="ghost" disabled={busy} onClick={() => setMoving(!moving)}>{moving ? 'Cancel' : 'Change parent'}</Button>
        </div>}
        {moving && <form className="grid gap-3 border-l-2 border-border pl-4" onSubmit={async event => {
          event.preventDefault(); const values = new FormData(event.currentTarget);
          if (await mutate(`${base}/resources/${selected}/parent`, { parentId: formValue(values, 'parent') }) && alive.current) { setMoving(false); await reload(); }
        }}><fieldset disabled={busy} className="grid gap-3"><Choice label="New parent" name="parent" items={parentChoices.map(resource => ({ id: resource.id, name: resourceLabel(resource) }))} defaultValue={current.resource.parentId || ''} disabled={busy} />
          <p className="text-sm text-muted-foreground">Inherited permissions and denials will follow the new parent.</p><FormActions busy={busy} label="Change parent" /></fieldset></form>}
      </section>
      {adding && <form onSubmit={submit} className={formClass}>
        <fieldset disabled={busy} className="grid gap-4">
          <Choice label="Share with" items={[{ id: 'user', name: 'Person' }, { id: 'group', name: 'Group' }]} value={subjectType} onValueChange={value => setSubjectType(value)} disabled={busy} />
          <Choice key={subjectType} label={subjectType === 'user' ? 'Person' : 'Group'} name="subject" items={subjectType === 'user' ? data.members.filter(person => person.active).map(person => ({ id: person.id, name: personLabel(person) })) : data.groups} disabled={busy} />
          <Choice label="Role" name="role" items={data.roles.filter(item => !item.name.startsWith('Owner:'))} value={roleId} onValueChange={value => setRoleId(value)} disabled={busy} />
          {role && <p className="text-sm text-muted-foreground">{permissions(role.actions)}</p>}
          <Choice label="Permissions" items={[{ id: 'allow', name: 'Allow this role' }, { id: 'deny', name: 'Deny this role' }]} value={effect} onValueChange={value => setEffect(value)} disabled={busy} />
          {effect === 'deny' && <p className="text-sm text-muted-foreground">Denials override other allowed permissions, including on child resources.</p>}
          <label className="flex items-center gap-2 text-sm"><input name="delegable" type="checkbox" />Allow further sharing of these permissions</label>
          <Field label="Expires (optional)"><Input name="expiry" type="datetime-local" /></Field>
          <FormActions busy={busy} label="Save access" />
        </fieldset>
      </form>}
      {!current.grants.length && <Empty>No direct or inherited assignments.</Empty>}
      <DividedList card>{current.grants.map(grant => {
        const subject = grant.subjectName || (grant.subject_type === 'user' ? data.members.find(member => member.id === grant.subject_id)?.name : data.groups.find(group => group.id === grant.subject_id)?.name) || (grant.subject_type === 'group' ? 'Removed group' : 'Removed person');
        const scope = grant.scopeName || resources.find(resource => resource.id === grant.resource_id)?.name || 'Parent resource';
        return <DetailRow key={grant.id} icon={<Shield size={16} />} title={<>{subject} · {roleLabel(grant.roleName)}</>}
          meta={<>{grant.effect === 'deny' ? 'Denied' : 'Allowed'}{grant.depth > 0 ? ` · Inherited from ${scope}` : ' · Direct access'}{grant.delegable && ' · May share'}{grant.expires_at && ` · ${new Date(grant.expires_at).getTime() <= Date.now() ? 'Expired' : 'Expires'} ${new Date(grant.expires_at).toLocaleString()}`}</>}
          actions={grant.depth === 0 && <Button size="sm" variant="secondary" disabled={busy} aria-label={`Revoke ${roleLabel(grant.roleName)} for ${subject}`} onClick={async () => { if (await mutate(`${base}/grants/${grant.id}`, {}, 'DELETE') && alive.current) await reload(); }}>Revoke</Button>} />;
      })}</DividedList>
    </>}
  </>;
}
