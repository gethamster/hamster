import { useCallback, useEffect, useRef, useState } from 'react';
import { request } from '@/api';
import { useAuth } from '@/auth/AuthBoundary';
import { Button } from '@/components/ui/button';
import { PanelContentHeader } from '@/components/PanelContentHeader';
import { BasicPages } from './BasicPages';
import { GroupsPage, RolesPage } from './GroupsRolesPages';
import { AccessPage } from './AccessPage';
import { ActivityPage } from './ActivityPage';
import { pageTitles, type AdminData, type OrganizationPage } from './admin-types';
export type { OrganizationPage } from './admin-types';

export function OrganizationAdmin({ orgId, page }: { orgId: string; page: OrganizationPage }) {
  const { refresh: refreshSession } = useAuth();
  const mounted = useRef(true);
  const [data, setData] = useState<AdminData | null>(null);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const base = `/api/v1/admin/organizations/${encodeURIComponent(orgId)}`;
  const refresh = useCallback(async (signal?: AbortSignal) => {
    const next = await request<AdminData>(base, { signal });
    if (mounted.current && !signal?.aborted) setData(next);
  }, [base]);
  useEffect(() => {
    mounted.current = true;
    const abort = new AbortController();
    setData(null);
    setError('');
    void refresh(abort.signal).catch(failure => {
      if (!abort.signal.aborted) setError(failure instanceof Error ? failure.message : 'Organization settings could not be loaded.');
    });
    return () => { mounted.current = false; abort.abort(); };
  }, [refresh]);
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
      if (mounted.current) setError(failure instanceof Error ? failure.message : 'The change could not be saved.');
      return false;
    } finally { if (mounted.current) setBusy(false); }
  }
  const props = data ? { data, base, busy, mutate } : null;
  return <section aria-label={`${pageTitles[page]} settings`} className="grid gap-5">
    {!data && <PanelContentHeader title={pageTitles[page]} />}
    {error && <div role="alert" className="flex flex-wrap items-center gap-3 text-sm text-destructive">
      <p>{error}</p>
      {!data && <Button variant="secondary" onClick={() => { setError(''); void refresh().catch(failure => setError(failure.message)); }}>Try again</Button>}
    </div>}
    {!data && !error && <p role="status" className="py-5 text-sm text-muted-foreground">Loading {pageTitles[page].toLowerCase()}…</p>}
    {props && <>
      {(page === 'people' || page === 'units' || page === 'projects') && <BasicPages {...props} page={page} />}
      {page === 'groups' && <GroupsPage {...props} />}
      {page === 'roles' && <RolesPage {...props} />}
      {page === 'access' && <AccessPage {...props} />}
      {page === 'activity' && <ActivityPage data={props.data} />}
    </>}
  </section>;
}
