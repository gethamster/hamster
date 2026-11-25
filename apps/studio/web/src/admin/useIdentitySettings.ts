import { useCallback, useEffect, useRef, useState } from 'react';
import { ApiError, request } from '@/api';
import { toast } from '@/components/ui/sonner';
import { runAction } from '../run-action';
import { useRefreshOnReturn } from '@/hooks/useRefreshOnReturn';
import { ADMIN_RELOAD_TOAST, reloadWarning } from './AdminControls';
import { failedReadOutcome, userMessage } from "../api-errors.mjs";

export type IdentityMember = { id: string; name: string; email?: string; active: boolean; recovery: boolean; subject?: string };
export type IdentityData = {
  issuer: string; mode: string; users: IdentityMember[]; providers: { id: string; name: string }[];
  invitations: { id: string; subject: string; name?: string | null; email?: string | null; expiresAt?: string; existingAccount?: boolean }[];
  capabilities?: { manageIdentity: boolean; inviteMembers?: boolean; inviteNewIdentity: boolean; emailInvitations?: boolean };
  invitationPolicyError: string | null;
};

/** Unhandled form refusals and failed reads use `error`; `onError` can consume field refusals.
 * Button actions supply `toastId`, as `Mutate` does. */
export function useIdentitySettings(orgId: string, onChanged?: () => Promise<boolean>) {
  const [data, setData] = useState<IdentityData | null>(null);
  const [error, setError] = useState(''), [notice, setNotice] = useState(''), [busy, setBusy] = useState(false);
  const [reauthenticate, setReauthenticate] = useState(false), [refused, setRefused] = useState(false);
  const operating = useRef(false), alive = useRef(true);
  const base = `/api/v1/identity/${encodeURIComponent(orgId)}`;
  const refresh = useCallback(async () => {
    const value = await request<IdentityData>(base);
    if (alive.current) { setData(value); setError(''); }
  }, [base]);
  const readFailed = useCallback((e: unknown, shown: boolean, started: boolean) => {
    if (!alive.current) return;
    const outcome = failedReadOutcome(e, { shown, started });
    if (outcome === 'silent') return;
    if (outcome === 'toast') reloadWarning('identity settings', ADMIN_RELOAD_TOAST, e);
    else { setData(null); setError(userMessage(e, 'Identity settings could not be loaded. Refresh the page.')); setRefused(outcome === 'refused'); }
  }, []);
  useEffect(() => {
    alive.current = true;
    setData(null); setError(''); setNotice(''); setRefused(false);
    void refresh().catch(e => readFailed(e, false, false));
    return () => { alive.current = false; };
  }, [refresh, readFailed]);
  useRefreshOnReturn(() => {
    if (data) void refresh().catch(e => readFailed(e, true, false));
  });
  /** `work` may return its success sentence; it is toasted only once every reload after the change has loaded. */
  async function act(work: () => Promise<string | void>, { toastId, onError, onFormError }: {
    toastId?: string;
    onError?: (error: unknown) => boolean;
    onFormError?: (message: string) => void;
  } = {}) {
    if (operating.current) return;
    operating.current = true; setBusy(true); setError(''); setNotice('');
    try {
      let saved: string | void = '';
      if (await runAction(async () => { saved = await work(); }, { toastId, onFormError: message => { if (alive.current) (onFormError ?? setError)(message); }, describe: e => {
        if (onError?.(e)) return null;
        if (e instanceof ApiError && e.code === 'reauthentication_required') { if (alive.current) setReauthenticate(true); return null; }
        return userMessage(e, 'The change could not be completed. Refresh the page.');
      } }) !== 'ok') return;
      const loaded = await refresh().then(() => true, e => { readFailed(e, true, true); return false; });
      if (await onChanged?.() !== false && loaded && saved) toast.success(saved, { id: 'identity:saved' });
    } finally { operating.current = false; if (alive.current) setBusy(false); }
  }
  const retry = () => { setError(''); void refresh().catch(e => readFailed(e, false, true)); };
  return { base, data, error, refused, notice, busy, reauthenticate, act, retry, setNotice, alive };
}
