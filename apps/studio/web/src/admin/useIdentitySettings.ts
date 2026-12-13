import type { InvitationAccess } from './InviteAccess';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { ApiError, request } from '@/api';
import { useAuth } from '@/auth/AuthBoundary';
import { settingsQueryKey } from '@/workspace-query-keys.mjs';
import { toast } from '@/components/ui/sonner';
import { runAction } from '../run-action';
import { useRefreshOnReturn } from '@/hooks/useRefreshOnReturn';
import { ADMIN_RELOAD_TOAST, reloadWarning } from './AdminControls';
import { failedReadOutcome, userMessage } from "../api-errors.mjs";

export type IdentityMember = { id: string; name: string; email?: string; active: boolean; recovery: boolean; subject?: string };
export type IdentityData = {
  issuer: string; mode: string; users: IdentityMember[]; providers: { id: string; name: string }[];
  invitations: { id: string; subject: string; name?: string | null; email?: string | null; expiresAt?: string; existingAccount?: boolean; access?: InvitationAccess; note?: string | null }[];
  capabilities?: { manageIdentity: boolean; inviteMembers?: boolean; inviteNewIdentity: boolean; emailInvitations?: boolean };
  invitationPolicyError: string | null;
};

/** Unhandled form refusals and failed reads use `error`; `onError` can consume field refusals.
 * Button actions supply `toastId`, as `Mutate` does. */
export function useIdentitySettings(orgId: string, onChanged?: () => Promise<boolean>) {
  const { session } = useAuth();
  const userId = session.user.id;
  const queryClient = useQueryClient();
  const queryKey = useMemo(() => settingsQueryKey(orgId, '', userId, 'identity'), [orgId, userId]);
  const [loadError, setLoadError] = useState('');
  const [refusal, setRefusal] = useState('');
  const [notice, setNotice] = useState('');
  const [busy, setBusy] = useState(false);
  const [reauthenticate, setReauthenticate] = useState(false);
  const operating = useRef(false), alive = useRef(true);
  const base = `/api/v1/identity/${encodeURIComponent(orgId)}`;

  const readFailed = useCallback((e: unknown, shown: boolean, started: boolean) => {
    if (!alive.current) return;
    const outcome = failedReadOutcome(e, { shown, started });
    if (outcome === 'silent') return;
    if (outcome === 'toast') reloadWarning('identity settings', ADMIN_RELOAD_TOAST, e);
    else if (outcome === 'refused') {
      queryClient.setQueryData(queryKey, null);
      setRefusal(userMessage(e, 'Identity settings could not be loaded. Refresh the page.'));
      setLoadError('');
    } else {
      setLoadError(userMessage(e, 'Identity settings could not be loaded. Refresh the page.'));
    }
  }, [queryClient, queryKey]);

  const identityQuery = useQuery<IdentityData | null>({
    queryKey,
    staleTime: 30_000,
    retry: false,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
    queryFn: async ({ signal }) => {
      try {
        const value = await request<IdentityData>(base, { signal });
        if (alive.current && !signal.aborted) {
          setLoadError('');
          setRefusal('');
        }
        return value;
      } catch (failure) {
        if (alive.current && !signal.aborted) {
          readFailed(failure, queryClient.getQueryData(queryKey) != null, false);
        }
        throw failure;
      }
    },
  });

  const refresh = useCallback(async () => {
    const value = await queryClient.fetchQuery<IdentityData>({
      queryKey,
      queryFn: ({ signal }) => request<IdentityData>(base, { signal }),
      staleTime: 0,
      retry: false,
    });
    if (alive.current) {
      setLoadError('');
      setRefusal('');
    }
    return value;
  }, [base, queryClient, queryKey]);

  useEffect(() => {
    alive.current = true;
    setLoadError(''); setRefusal(''); setNotice('');
    return () => { alive.current = false; };
  }, [queryKey]);

  useRefreshOnReturn(() => {
    if (queryClient.getQueryData(queryKey)) void refresh().catch(e => readFailed(e, true, false));
  });

  /** `work` may return its success sentence; it is toasted only once every reload after the change has loaded. */
  async function act(work: () => Promise<string | void>, { toastId, onError, onFormError }: {
    toastId?: string;
    onError?: (error: unknown) => boolean;
    onFormError?: (message: string) => void;
  } = {}) {
    if (operating.current) return;
    operating.current = true; setBusy(true); setLoadError(''); setNotice('');
    try {
      let saved: string | void = '';
      if (await runAction(async () => { saved = await work(); }, { toastId, onFormError: message => { if (alive.current) (onFormError ?? setLoadError)(message); }, describe: e => {
        if (onError?.(e)) return null;
        if (e instanceof ApiError && e.code === 'reauthentication_required') { if (alive.current) setReauthenticate(true); return null; }
        return userMessage(e, 'The change could not be completed. Refresh the page.');
      } }) !== 'ok') return;
      const loaded = await refresh().then(() => true, e => { readFailed(e, true, true); return false; });
      if (await onChanged?.() !== false && loaded && saved) toast.success(saved, { id: 'identity:saved' });
    } finally { operating.current = false; if (alive.current) setBusy(false); }
  }
  const retry = () => { setLoadError(''); void refresh().catch(e => readFailed(e, false, true)); };
  const data = identityQuery.data ?? null;
  const error = refusal || loadError;
  const refused = !!refusal;
  return { base, data, error, refused, notice, busy, reauthenticate, act, retry, setNotice, alive };
}
