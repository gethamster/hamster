import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { isTransientError, request } from '@/api';
import { settingsQueryKey } from '@/workspace-query-keys.mjs';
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
import { AccessPage, resourceAccessQueryKey } from './AccessPage';
import { ActivityPage } from './ActivityPage';
import { Field, formClass, ADMIN_RELOAD_TOAST, reloadWarning } from './AdminControls';
import { pageTitles, type Access, type AccessData, type AdminData, type Mutate, type OrganizationPage, type ProjectAccessOptions } from './admin-types';
import { isAccessRefusal, userMessage } from "../api-errors.mjs";
export type { OrganizationPage } from './admin-types';

type LoadedData = { kind: 'organization'; data: AdminData } | { kind: 'access'; data: AccessData };

export function OrganizationAdmin({ orgId, projectId, page }: { orgId: string; projectId: string; page: OrganizationPage }) {
  const { session, refresh: refreshSession } = useAuth();
  const queryClient = useQueryClient();
  const canManageOrganization = !!session.organizations.find(organization => organization.id === orgId)?.canManageOrganization;
  const mounted = useRef(true);
  const [error, setError] = useState('');
  const [retryable, setRetryable] = useState(false);
  const [busy, setBusy] = useState(false);
  // A once-shown link stays through reloads until hidden or the page is left; People also ends an
  // invitation's link once that invitation is no longer pending.
  const [privateLink, setPrivateLink] = useState<PrivateLink | null>(null);
  const base = `/api/v1/admin/organizations/${encodeURIComponent(orgId)}`;
  const queryKey = useMemo(
    () => settingsQueryKey(orgId, page === 'access' ? projectId : '', session.user.id, page === 'access' ? 'access' : 'organization'),
    [orgId, projectId, session.user.id, page],
  );

  const fetchData = useCallback(async (signal?: AbortSignal): Promise<LoadedData> => {
    if (page === 'access') {
      const [options, overview] = await Promise.all([
        request<ProjectAccessOptions>(`${base}/projects/${encodeURIComponent(projectId)}/access-options`, { signal }),
        canManageOrganization ? request<AdminData>(base, { signal }) : Promise.resolve(null),
      ]);
      return { kind: 'access', data: { projects: [options.project], members: options.members, groups: options.groups, roles: options.roles, tiers: options.tiers, resources: overview?.resources ?? [] } };
    }
    return { kind: 'organization', data: await request<AdminData>(base, { signal }) };
  }, [base, page, projectId, canManageOrganization]);

  const query = useQuery<LoadedData>({
    queryKey,
    retry: false,
    queryFn: async ({ signal }) => {
      try {
        const next = await fetchData(signal);
        if (mounted.current && !signal.aborted) {
          setError('');
          setRetryable(false);
        }
        return next;
      } catch (failure) {
        if (!signal.aborted && mounted.current) {
          if (isAccessRefusal(failure)) {
            queryClient.removeQueries({ queryKey, exact: true });
            setError(userMessage(failure));
            setRetryable(false);
          } else if (queryClient.getQueryData(queryKey) === undefined) {
            setError(userMessage(failure, 'Organization settings could not be loaded. Refresh the page.'));
            setRetryable(isTransientError(failure));
          }
        }
        throw failure;
      }
    },
  });

  useEffect(() => {
    mounted.current = true;
    setError('');
    setRetryable(false);
    return () => { mounted.current = false; };
  }, [queryKey]);

  useEffect(() => {
    if (page !== 'access' || !projectId) return;
    void queryClient.prefetchQuery({
      queryKey: resourceAccessQueryKey(orgId, projectId, session.user.id),
      queryFn: ({ signal }) => request<Access>(`${base}/resources/${projectId}/access`, { signal }),
      staleTime: 30_000,
      retry: false,
    });
  }, [page, orgId, projectId, session.user.id, base, queryClient]);

  const data = query.data ?? null;

  function showRefusal(failure: unknown) {
    queryClient.removeQueries({ queryKey, exact: true });
    setError(userMessage(failure));
    setRetryable(false);
  }
  const load = useCallback(() => {
    setError('');
    return query.refetch();
  }, [query]);
  // A reload nobody started keeps the page through a failure, unless access itself was refused.
  useRefreshOnReturn(() => {
    if (!data) return;
    void fetchData().then(next => {
      if (mounted.current) queryClient.setQueryData(queryKey, next);
    }).catch(failure => {
      if (mounted.current && isAccessRefusal(failure)) showRefusal(failure);
    });
  });
  // After a saved change: a failed reload only means the page may be out of date, unless access itself was refused. Resolves whether it loaded.
  async function reloadAfterChange() {
    try {
      const next = await fetchData();
      if (mounted.current) queryClient.setQueryData(queryKey, next);
      return true;
    } catch (failure) {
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
    {page === 'access' && data?.kind === 'access' && <AccessPage data={data.data} base={base} busy={busy} mutate={mutate} orgId={orgId} projectId={projectId} canManageOrganization={canManageOrganization} />}
  </section>;
}
