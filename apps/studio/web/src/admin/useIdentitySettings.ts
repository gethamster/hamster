import { useCallback, useEffect, useRef, useState } from 'react';
import { ApiError, request } from '@/api';
import { toast } from '@/components/ui/sonner';
import { userMessage } from "../api-errors.mjs";

export type IdentityMember = { id: string; name: string; email?: string; active: boolean; recovery: boolean; subject?: string };
export type IdentityData = {
  issuer: string; mode: string; users: IdentityMember[]; providers: { id: string; name: string }[];
  invitations: { id: string; subject: string; expiresAt?: string }[];
  capabilities?: { manageIdentity: boolean; inviteNewIdentity: boolean };
  invitationPolicyError: string | null;
};

/** Existing identity API shared by People account actions and organization sign-in configuration.
 * `error` is the first load's failure; a failed action toasts under `actionToastId`. */
export function useIdentitySettings(orgId: string, actionToastId: string, onChanged?: () => Promise<void>) {
  const [data, setData] = useState<IdentityData | null>(null);
  const [error, setError] = useState(''), [notice, setNotice] = useState(''), [busy, setBusy] = useState(false);
  const [reauthenticate, setReauthenticate] = useState(false);
  const operating = useRef(false), alive = useRef(true);
  const base = `/api/v1/identity/${encodeURIComponent(orgId)}`;
  const refresh = useCallback(async () => {
    const value = await request<IdentityData>(base);
    if (alive.current) setData(value);
  }, [base]);
  useEffect(() => {
    alive.current = true;
    setData(null); setError(''); setNotice('');
    void refresh().catch(e => { if (alive.current) setError(userMessage(e, 'Identity settings could not be loaded. Refresh the page.')); });
    return () => { alive.current = false; };
  }, [refresh]);
  async function act(work: () => Promise<void>) {
    if (operating.current) return;
    operating.current = true; setBusy(true); setError(''); setNotice('');
    try { await work(); await refresh(); await onChanged?.(); }
    catch (e) {
      if (alive.current) {
        // Try again after a failed first load also runs through `act`; its failure stays in place of the content.
        if (data) toast.error(userMessage(e, 'The change could not be completed. Refresh the page.'), { id: actionToastId });
        else setError(userMessage(e, 'The change could not be completed. Refresh the page.'));
        if (e instanceof ApiError && e.code === 'reauthentication_required') setReauthenticate(true);
      }
    } finally { operating.current = false; if (alive.current) setBusy(false); }
  }
  return { base, data, error, notice, busy, reauthenticate, act, refresh, setNotice, alive };
}
