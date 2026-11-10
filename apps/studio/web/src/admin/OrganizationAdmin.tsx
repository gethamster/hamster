import { useCallback, useEffect, useRef, useState } from 'react';
import { isTransientError, request } from '@/api';
import { useAuth } from '@/auth/AuthBoundary';
import { Button } from '@/components/ui/button';
import { PanelContentHeader } from '@/components/PanelContentHeader';
import { LoadingPulse } from '@/components/LoadingPulse';
import { PeopleSettings } from './PeopleSettings';
import { BasicPages } from './BasicPages';
import { GroupsPage, RolesPage } from './GroupsRolesPages';
import { AccessPage } from './AccessPage';
import { ActivityPage } from './ActivityPage';
import { pageTitles, type AdminData, type OrganizationPage } from './admin-types';
import { userMessage } from "../api-errors.mjs";
export type { OrganizationPage } from './admin-types';

export function OrganizationAdmin({ orgId, projectId, page }: { orgId: string; projectId: string; page: OrganizationPage }) {
  const { refresh: refreshSession } = useAuth();
  const mounted = useRef(true);
  const [data, setData] = useState<AdminData | null>(null);
  const [error, setError] = useState('');
  const [retryable, setRetryable] = useState(false);
  const [busy, setBusy] = useState(false);
  const base = `/api/v1/admin/organizations/${encodeURIComponent(orgId)}`;
  const refresh = useCallback(async (signal?: AbortSignal) => {
    const next = await request<AdminData>(base, { signal });
    if (mounted.current && !signal?.aborted) setData(next);
  }, [base]);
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
    setError('');
    try {
      await request(path, { method, body: JSON.stringify(body) });
      await refreshSession();
      if (!mounted.current) return false;
      await refresh();
      return mounted.current;
    } catch (failure) {
      if (mounted.current) setError(userMessage(failure, 'The change could not be saved. Refresh the page.'));
      return false;
    } finally { if (mounted.current) setBusy(false); }
  }
  const props = data ? { data, base, busy, mutate } : null;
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
      {page === 'access' && <AccessPage {...props} projectId={projectId} />}
      {page === 'activity' && <ActivityPage data={props.data} />}
    </>}
  </section>;
}
