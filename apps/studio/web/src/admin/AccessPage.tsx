import { useEffect, useId, useMemo, useRef, useState, type FormEvent } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Checkbox } from '@/components/ui/checkbox';
import { Shield } from 'lucide-react';
import { isTransientError, request } from '@/api';
import { useAuth } from '@/auth/AuthBoundary';
import { settingsQueryKey } from '@/workspace-query-keys.mjs';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { PanelContentHeader } from '@/components/PanelContentHeader';
import { PanelAddAction } from '@/components/PanelAddAction';
import { DividedList } from '@/components/DividedList';
import { DetailRow } from '@/components/DetailRow';
import { ConfirmInline } from '@/components/ConfirmInline';
import { SettingsActions, SettingsNote, SettingsRow, SettingsSection, SettingsStatus } from '@/components/SettingsSection';
import { LoadingPulse } from '@/components/LoadingPulse';
import { Choice, Field, FormActions, formClass, formValue, ADMIN_RELOAD_TOAST, reloadWarning } from './AdminControls';
import { useAdminForm } from './useAdminForm';
import { kindLabels, personLabel, permissions, type Access, type AccessPageProps, type Resource } from './admin-types';
import { failedReadOutcome, isAccessRefusal, userMessage } from "../api-errors.mjs";
import { ProjectInvite } from './InviteAccess';

const roleLabel = (name: string) => name.startsWith('Owner:') ? 'Owner' : name;

export function resourceAccessQueryKey(orgId: string, resourceId: string, userId: string) {
  return settingsQueryKey(orgId, resourceId, userId, 'resource-access');
}

// Access is granted only on the project selected in Settings; finer-grained resources are not offered here.
export function AccessPage(props: AccessPageProps & { projectId: string; orgId?: string }) {
  // The general resource directory can be truncated; the project list is complete.
  const selected = props.data.projects.some(project => project.id === props.projectId) ? props.projectId : '';
  const resource = useResourceAccess(props.base, selected, props.orgId);
  return <AccessView key={selected} {...props} {...resource} />;
}

/** One resource's access, loaded from `base` and reloaded after a change. */
export function useResourceAccess(base: string, resourceId: string, orgId = '') {
  const { session } = useAuth();
  const queryClient = useQueryClient();
  const queryKey = useMemo(
    () => resourceAccessQueryKey(orgId, resourceId, session.user.id),
    [orgId, resourceId, session.user.id],
  );
  const mounted = useRef(true);
  const [error, setError] = useState('');
  const [retryable, setRetryable] = useState(false);

  useEffect(() => {
    mounted.current = true;
    setError('');
    setRetryable(false);
    return () => { mounted.current = false; };
  }, [queryKey]);

  const query = useQuery<Access | null>({
    queryKey,
    enabled: !!resourceId,
    staleTime: 30_000,
    retry: false,
    queryFn: async ({ signal }) => {
      try {
        const next = await request<Access>(`${base}/resources/${resourceId}/access`, { signal });
        if (mounted.current && !signal.aborted) {
          setError('');
          setRetryable(false);
        }
        return next;
      } catch (failure) {
        if (!signal.aborted && mounted.current) {
          if (isAccessRefusal(failure)) {
            queryClient.setQueryData(queryKey, null);
            setError(userMessage(failure));
            setRetryable(false);
          } else if (queryClient.getQueryData(queryKey) == null) {
            setError(userMessage(failure));
            setRetryable(isTransientError(failure));
          }
        }
        throw failure;
      }
    },
  });

  const access = resourceId ? (query.data ?? null) : null;
  const queryRefusal = !!query.error && isAccessRefusal(query.error);
  const queryFatalError = query.error && (queryRefusal || !query.data) ? query.error : null;
  const effectiveError = error || (queryFatalError ? userMessage(queryFatalError) : '');
  const effectiveRetryable = error ? retryable : (queryFatalError ? !queryRefusal && isTransientError(queryFatalError) : false);

  async function reload() {
    if (!resourceId) return;
    try {
      const value = await request<Access>(`${base}/resources/${resourceId}/access`);
      if (mounted.current) {
        queryClient.setQueryData(queryKey, value);
        setError('');
        setRetryable(false);
      }
    } catch (failure) {
      if (!mounted.current) return;
      // Try again runs with nothing loaded; a reload after a saved change runs with the grants on screen.
      const shown = queryClient.getQueryData(queryKey) != null;
      if (failedReadOutcome(failure, { shown, started: true }) === 'toast') {
        reloadWarning('access', ADMIN_RELOAD_TOAST, failure);
      } else {
        queryClient.setQueryData(queryKey, null);
        setError(userMessage(failure, 'Access could not be loaded. Refresh the page.'));
        setRetryable(isTransientError(failure));
      }
    }
  }
  return { access, loading: query.isLoading, error: effectiveError, retryable: effectiveRetryable, reload };
}

/** A project's access as loaded: who holds which role on it, its inheritance and parent, and the form to add access.
 * Every change goes through `mutate`, then `reload`. */
export function AccessView({ data, busy, base, mutate, canManageOrganization = false, projectId, orgId, access, loading, error, retryable, reload }: AccessPageProps & {
  projectId: string; orgId?: string; access: Access | null; loading: boolean; error: string; retryable: boolean; reload: () => Promise<void>;
}) {
  const [adding, setAdding] = useState(false);
  const [inviting, setInviting] = useState(false);
  const form = useAdminForm(mutate);
  const [subjectType, setSubjectType] = useState('user');
  const [subjectId, setSubjectId] = useState('');
  const [roleId, setRoleId] = useState('');
  const [effect, setEffect] = useState('allow');
  const [inheritance, setInheritance] = useState(false);
  const [moving, setMoving] = useState(false);
  const [revoking, setRevoking] = useState<string | null>(null);
  const delegableId = useId();
  const resources = data.resources || [];
  const selected = data.projects.some(project => project.id === projectId) ? projectId : '';
  const current = access?.resource.id === selected ? access : null;
  const chosen = current?.resource;
  // The default roles come first; a project role replaces the person's workspace role here. Custom roles add to it.
  const tiers = (data.tiers ?? []).filter(item => item.canGrant);
  const custom = data.roles.filter(item => item.canGrant && !item.name.startsWith('Owner:') && !item.actions.includes('manage_org'));
  const roles = [...tiers, ...custom];
  const role = roles.find(item => item.id === roleId);
  const isTier = tiers.some(item => item.id === roleId);
  const people = data.members.filter(person => person.active && person.kind !== 'guest').map(person => ({ id: person.id, name: personLabel(person) }));
  const subjects = subjectType === 'user' ? people : data.groups;
  const canAdd = roles.length > 0 && (people.length > 0 || data.groups.length > 0);
  const canSave = !!role && subjects.some(subject => subject.id === subjectId);
  const resourceLabel = (resource: Resource) => {
    const project = data.projects.find(item => item.id === resource.projectId);
    return `${resource.name} · ${kindLabels[resource.kind] || 'Resource'}${resource.context ? ` · ${resource.context}` : project && project.id !== resource.id ? ` · ${project.name}` : ''}`;
  };
  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!current || !role || !canSave || busy) return;
    const values = new FormData(event.currentTarget);
    const expiry = formValue(values, 'expiry');
    const success = await form.submit(`${base}/grants`, {
      resourceId: selected, subjectType, subjectId, roleId: role.id,
      effect: isTier ? 'allow' : effect, delegable: !isTier && values.has('delegable'), expiresAt: expiry ? new Date(expiry).toISOString() : null,
    });
    if (success) { setAdding(false); await reload(); }
  }
  async function changeInheritance() {
    if (current?.canChangeInheritance && await mutate(`${base}/resources/${selected}/access`, { private: !current.resource.private }, { toastId: 'admin:inheritance' })) {
      setInheritance(false); await reload();
    }
  }
  const parentChoices = chosen ? resources.filter(resource => {
    if (resource.id === chosen.id) return false;
    if (chosen.kind === 'business_unit' || chosen.kind === 'project') return resource.kind === 'organization' || resource.kind === 'business_unit';
    return resource.projectId === chosen.projectId;
  }) : [];
  return <>
    <PanelContentHeader title="Access" actions={current && <div className="flex flex-wrap gap-2">
      {canManageOrganization && orgId && chosen?.kind === 'project' && <Button size="sm" variant="secondary" aria-expanded={inviting} disabled={busy} onClick={() => { setInviting(!inviting); setAdding(false); }}>Invite people</Button>}
      {canAdd && <PanelAddAction label="Add access" open={adding} disabled={busy} onToggle={() => { setAdding(!adding); setInviting(false); setInheritance(false); setMoving(false); form.clear(); }} />}
    </div>} />
    {!selected && <SettingsStatus label={data.projects.length ? 'Open a project to manage its access.' : 'No projects available'} />}
    {loading && <LoadingPulse label="Loading access…" />}
    {error && <div role="alert" className="flex flex-wrap items-center gap-3 text-sm text-destructive"><p>{error}</p>{retryable && <Button size="sm" variant="secondary" onClick={() => void reload()}>Try again</Button>}</div>}
    {current && <>
      <SettingsSection>
        <SettingsNote>{`Your permissions: ${permissions(current.effectiveActions) || 'None'}`}</SettingsNote>
        <DividedList as="div" card><SettingsRow label="Inheritance" description={current.resource.private ? 'Only direct access and participants' : 'Inherits access from its parent'} control={current.canChangeInheritance && <Button size="sm" variant="secondary" disabled={busy} aria-label="Change inheritance" aria-expanded={inheritance} onClick={() => { setInheritance(!inheritance); setAdding(false); }}>Change</Button>} />
          {canManageOrganization && chosen && chosen.kind !== 'organization' && <SettingsRow label="Parent" description={resources.find(resource => resource.id === current.resource.parentId)?.name || 'Parent resource'} control={<Button size="sm" variant="secondary" disabled={busy} aria-label="Change parent" aria-expanded={moving} onClick={() => { setMoving(!moving); setAdding(false); setInheritance(false); form.clear(); }}>Change</Button>} />}</DividedList>
        {current.canChangeInheritance && inheritance && <ConfirmInline label="Change inheritance"
          message={current.resource.private ? 'Allow permissions from parent resources? Parent denials continue to apply.' : 'Stop inheriting allowed permissions? Direct access and participants remain. Parent denials continue to apply.'}
          confirmLabel={current.resource.private ? 'Enable inheritance' : 'Restrict inherited access'} busy={busy}
          onConfirm={() => void changeInheritance()} onCancel={() => setInheritance(false)} />}
        {canManageOrganization && moving && <form className={formClass} aria-describedby={form.describedBy} onSubmit={async event => {
          event.preventDefault(); const values = new FormData(event.currentTarget);
          if (await form.submit(`${base}/resources/${selected}/parent`, { parentId: formValue(values, 'parent') })) { setMoving(false); await reload(); }
        }}><fieldset disabled={busy} className="grid gap-3"><Choice label="New parent" name="parent" items={parentChoices.map(resource => ({ id: resource.id, name: resourceLabel(resource) }))} defaultValue={current.resource.parentId || ''} disabled={busy} />
          <p className="text-sm text-muted-foreground">Inherited permissions and denials will follow the new parent.</p>{form.feedback}<FormActions busy={busy} label="Change parent" /></fieldset></form>}
      </SettingsSection>
      {inviting && orgId && chosen && <ProjectInvite orgId={orgId} project={{ id: chosen.id, name: chosen.name }} onDone={() => void reload()} />}
      {canAdd && adding && <form onSubmit={submit} className={formClass} aria-describedby={form.describedBy}>
        <fieldset disabled={busy} className="grid gap-4">
          <Choice label="Share with" items={[{ id: 'user', name: 'Person' }, { id: 'group', name: 'Group' }]} value={subjectType} onValueChange={value => { setSubjectType(value); setSubjectId(''); }} disabled={busy} />
          <Choice key={subjectType} label={subjectType === 'user' ? 'Person' : 'Group'} name="subject" items={subjects} value={subjectId} onValueChange={setSubjectId} disabled={busy} />
          <Choice label="Role" name="role" items={roles} value={roleId} onValueChange={setRoleId} disabled={busy} />
          {role && <p className="text-sm text-muted-foreground">{permissions(role.actions)}</p>}
          {isTier && <p className="text-sm text-muted-foreground">This role replaces the workspace role on this project.</p>}
          {!isTier && <>
            <Choice label="Permissions" items={[{ id: 'allow', name: 'Allow this role' }, { id: 'deny', name: 'Deny this role' }]} value={effect} onValueChange={value => setEffect(value)} disabled={busy} />
            {effect === 'deny' && <p className="text-sm text-muted-foreground">Denials override other allowed permissions, including on child resources.</p>}
            <SettingsRow label="Allow further sharing of these permissions" htmlFor={delegableId} control={<Checkbox id={delegableId} name="delegable" value="on" />} />
          </>}
          <Field label="Expires (optional)"><Input name="expiry" type="datetime-local" /></Field>
          {form.feedback}<SettingsActions busy={busy} disabled={!canSave} submitLabel="Save access" />
        </fieldset>
      </form>}
      <SettingsSection label="Who has access">
      {!current.grants.length && <SettingsStatus label="No direct or inherited assignments." />}
      <DividedList card>{current.grants.map(grant => {
        const subject = grant.subjectName || (grant.subject_type === 'user' ? data.members.find(member => member.id === grant.subject_id)?.name : data.groups.find(group => group.id === grant.subject_id)?.name) || (grant.subject_type === 'group' ? 'Removed group' : 'Removed person');
        const scope = grant.scopeName || resources.find(resource => resource.id === grant.resource_id)?.name || 'Parent resource';
        return <DetailRow key={grant.id} icon={<Shield size={16} />} title={<>{subject} · {roleLabel(grant.roleName)}</>}
          meta={<>{grant.effect === 'deny' ? 'Denied' : 'Allowed'}{grant.depth > 0 ? ` · Inherited from ${scope}` : ' · Direct access'}{grant.delegable && ' · May share'}{grant.expires_at && ` · ${new Date(grant.expires_at).getTime() <= Date.now() ? 'Expired' : 'Expires'} ${new Date(grant.expires_at).toLocaleString()}`}</>}
          actions={grant.depth === 0 && grant.canRevoke && <Button size="sm" variant="secondary" disabled={busy} aria-label={`Revoke ${roleLabel(grant.roleName)} for ${subject}`} aria-expanded={revoking === grant.id} onClick={() => setRevoking(revoking === grant.id ? null : grant.id)}>Revoke</Button>}
          panel={grant.depth === 0 && grant.canRevoke && revoking === grant.id && <ConfirmInline label={`Revoke ${roleLabel(grant.roleName)} for ${subject}`} message={`Revoke ${roleLabel(grant.roleName)} for ${subject}? You cannot undo this.`} confirmLabel="Revoke" busy={busy}
            onConfirm={async () => { if (grant.canRevoke && grant.depth === 0 && await mutate(`${base}/grants/${grant.id}`, {}, { method: 'DELETE', toastId: 'admin:revoke-grant' })) { setRevoking(null); await reload(); } }} onCancel={() => setRevoking(null)} />} />;
      })}</DividedList>
      </SettingsSection>
    </>}
  </>;
}
