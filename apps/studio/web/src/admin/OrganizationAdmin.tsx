import { useCallback, useEffect, useRef, useState } from 'react';
import { isTransientError, request } from '@/api';
import { useAuth } from '@/auth/AuthBoundary';
import { Button } from '@/components/ui/button';
import { toast } from '@/components/ui/sonner';
import { PanelContentHeader } from '@/components/PanelContentHeader';
import { LoadingPulse } from '@/components/LoadingPulse';
import { PeopleSettings } from './PeopleSettings';
import { BasicPages } from './BasicPages';
import { GroupsPage, RolesPage } from './GroupsRolesPages';
import { AccessPage } from './AccessPage';
import { ActivityPage } from './ActivityPage';
import { pageTitles, type AccessData, type AdminData, type OrganizationPage, type ProjectAccessOptions } from './admin-types';
import { userMessage } from "../api-errors.mjs";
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
  const base = `/api/v1/admin/organizations/${encodeURIComponent(orgId)}`;
  const refresh = useCallback(async (signal?: AbortSignal) => {
    let next: LoadedData;
    if (page === 'access') {
      const [options, overview] = await Promise.all([
        request<ProjectAccessOptions>(`${base}/projects/${encodeURIComponent(projectId)}/access-options`, { signal }),
        canManageOrganization ? request<AdminData>(base, { signal }) : Promise.resolve(null),
      ]);
      next = { kind: 'access', data: { projects: [options.project], members: options.members, groups: options.groups, roles: options.roles, resources: overview?.resources ?? [] } };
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
  async function mutate(path: string, body: unknown, method = 'POST') {
    setBusy(true);
    try {
      await request(path, { method, body: JSON.stringify(body) });
      await refreshSession();
      if (!mounted.current) return false;
      await refresh();
      return mounted.current;
    } catch (failure) {
      toast.error(userMessage(failure, 'The change could not be saved. Refresh the page.'), { id: 'admin:save' });
      return false;
    } finally { if (mounted.current) setBusy(false); }
  }
  const props = data?.kind === 'organization' ? { data: data.data, base, busy, mutate } : null;
  return <section aria-label={`${pageTitles[page]} settings`} className="grid gap-5">
    {!data && <PanelContentHeader title={pageTitles[page]} />}
    {error && <div role="alert" className="flex flex-wrap items-center gap-3 text-sm text-destructive">
      <p>{error}</p>
      {!data && retryable && <Button variant="secondary" onClick={() => { setError(''); void load(); }}>Try again</Button>}
    </div>}
    {!data && !error && <LoadingPulse label={`Loading ${pageTitles[page].toLowerCase()}…`} />}
    {props && <>
      {page === 'people' && <PeopleSettings {...props} orgId={orgId} onChanged={refresh} />}
      {(page === 'units' || page === 'projects') && <BasicPages {...props} page={page} />}
      {page === 'groups' && <GroupsPage {...props} />}
      {page === 'roles' && <RolesPage {...props} />}
      {page === 'activity' && <ActivityPage data={props.data} />}
    </>}
    {page === 'access' && data?.kind === 'access' && <AccessPage data={data.data} base={base} busy={busy} mutate={mutate} projectId={projectId} canManageOrganization={canManageOrganization} />}
  </section>;
}
