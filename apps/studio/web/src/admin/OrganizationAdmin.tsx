import { useCallback, useEffect, useRef, useState } from 'react';
import { isTransientError, request } from '@/api';
import { useAuth } from '@/auth/AuthBoundary';
import { Button } from '@/components/ui/button';
import { runAction } from '../run-action';
import { Input } from '@/components/ui/input';
import { PanelContentHeader } from '@/components/PanelContentHeader';
import { LoadingPulse } from '@/components/LoadingPulse';
import { useRefreshOnReturn } from '@/hooks/useRefreshOnReturn';
import { PeopleSettings, type PrivateLink } from './PeopleSettings';
import { BasicPages } from './BasicPages';
import { GroupsPage, RolesPage } from './GroupsRolesPages';
import { AccessPage } from './AccessPage';
import { ActivityPage } from './ActivityPage';
import { Field, formClass, ADMIN_RELOAD_TOAST, reloadWarning } from './AdminControls';
import { pageTitles, type AccessData, type AdminData, type Mutate, type OrganizationPage, type ProjectAccessOptions } from './admin-types';
import { isAccessRefusal, userMessage } from "../api-errors.mjs";
export type { OrganizationPage } from './admin-types';

type LoadedData = { kind: 'organization'; data: AdminData } | { kind: 'access'; data: AccessData };

export function OrganizationAdmin({ orgId, projectId, page }: { orgId: string; projectId: string; page: OrganizationPage }) {
  const { session, refresh: refreshSession } = useAuth();
  const canManageOrganization = !!session.organizations.find(organization => organization.id === orgId)?.canManageOrganization;
  const mounted = useRef(true);
  const [data, setData] = useState<LoadedData | null>(null);
  const [error, setError] = useState('');
  const [retryable, setRetryable] = useState(false);
  const [busy, setBusy] = useState(false);
  // A once-shown link stays through reloads until hidden or the page is left; People also ends an
  // invitation's link once that invitation is no longer pending.
  const [privateLink, setPrivateLink] = useState<PrivateLink | null>(null);
  const base = `/api/v1/admin/organizations/${encodeURIComponent(orgId)}`;
  const refresh = useCallback(async (signal?: AbortSignal) => {
    let next: LoadedData;
    if (page === 'access') {
      const [options, overview] = await Promise.all([
        request<ProjectAccessOptions>(`${base}/projects/${encodeURIComponent(projectId)}/access-options`, { signal }),
        canManageOrganization ? request<AdminData>(base, { signal }) : Promise.resolve(null),
      ]);
      next = { kind: 'access', data: { projects: [options.project], members: options.members, groups: options.groups, roles: options.roles, tiers: options.tiers, resources: overview?.resources ?? [] } };
    } else {
      next = { kind: 'organization', data: await request<AdminData>(base, { signal }) };
    }
    if (mounted.current && !signal?.aborted) setData(next);
  }, [base, page, projectId, canManageOrganization]);
  const load = useCallback((signal?: AbortSignal) => refresh(signal).catch(failure => {
    if (signal?.aborted || !mounted.current) return;
    setError(userMessage(failure, 'Organization settings could not be loaded. Refresh the page.'));
    setRetryable(isTransientError(failure));
  }), [refresh]);
  useEffect(() => {
    mounted.current = true;
    const abort = new AbortController();
    setData(null);
    setError('');
    void load(abort.signal);
    return () => { mounted.current = false; abort.abort(); };
  }, [load]);
  function showRefusal(failure: unknown) {
    setData(null); setError(userMessage(failure)); setRetryable(false);
  }
  // A reload nobody started keeps the page through a failure, unless access itself was refused.
  useRefreshOnReturn(() => {
    if (!data) return;
    void refresh().catch(failure => {
      if (mounted.current && isAccessRefusal(failure)) showRefusal(failure);
    });
  });
  // After a saved change: a failed reload only means the page may be out of date, unless access itself was refused. Resolves whether it loaded.
  async function reloadAfterChange() {
    try { await refresh(); return true; }
    catch (failure) {
      if (!mounted.current) return false;
      if (isAccessRefusal(failure)) showRefusal(failure);
      else reloadWarning('organization settings', ADMIN_RELOAD_TOAST, failure);
      return false;
    }
  }
  const mutate: Mutate = async (path, body, { method = 'POST', toastId, onFormError } = {}) => {
    setBusy(true);
    setError('');
    try {
      if (await runAction(() => request(path, { method, body: JSON.stringify(body) }), { toastId, onFormError: message => { if (mounted.current) (onFormError ?? setError)(message); },
        describe: failure => userMessage(failure, 'The change could not be saved. Refresh the page.') }) !== 'ok') return false;
      await refreshSession();
      if (!mounted.current) return false;
      // The change was saved, so the caller still closes its form.
      await reloadAfterChange();
      return mounted.current;
    } finally { if (mounted.current) setBusy(false); }
  };
  const props = data?.kind === 'organization' ? { data: data.data, base, busy, mutate } : null;
  const linkPanel = privateLink && <>
    {privateLink.notice && <p role="status" className="text-sm">{privateLink.notice}</p>}
    <div className={formClass}>
      <Field label={privateLink.label}><Input readOnly value={privateLink.url} onFocus={e => e.currentTarget.select()} autoComplete="off" /></Field>
      <p className="text-sm text-muted-foreground">{privateLink.note ?? 'This link grants account access. Share it only with its intended recipient.'}</p>
      <Button variant="ghost" className="justify-self-start" onClick={() => setPrivateLink(null)}>Hide link</Button>
    </div>
  </>;
  return <section aria-label={`${pageTitles[page]} settings`} className="grid gap-5">
    {!data && <PanelContentHeader title={pageTitles[page]} />}
    {error && <div role="alert" className="flex flex-wrap items-center gap-3 text-sm text-destructive">
      <p>{error}</p>
      {!data && retryable && <Button variant="secondary" onClick={() => { setError(''); void load(); }}>Try again</Button>}
    </div>}
    {!props && linkPanel}
    {!data && !error && <LoadingPulse label={`Loading ${pageTitles[page].toLowerCase()}…`} />}
    {props && <>
      {page === 'people' && <PeopleSettings {...props} orgId={orgId} onChanged={reloadAfterChange} linkPanel={linkPanel} privateLink={privateLink} setPrivateLink={setPrivateLink} />}
      {(page === 'units' || page === 'projects') && <BasicPages {...props} page={page} />}
      {page === 'groups' && <GroupsPage {...props} />}
      {page === 'roles' && <RolesPage {...props} />}
      {page === 'activity' && <ActivityPage data={props.data} />}
    </>}
    {page === 'access' && data?.kind === 'access' && <AccessPage data={data.data} base={base} busy={busy} mutate={mutate} projectId={projectId} canManageOrganization={canManageOrganization} />}
  </section>;
}
