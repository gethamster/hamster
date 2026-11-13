import { useCallback, useEffect, useRef, useState } from 'react';
import { ApiError, request } from '@/api';
import { toast } from '@/components/ui/sonner';
import { failedReadOutcome, userMessage } from "../api-errors.mjs";

export type IdentityMember = { id: string; name: string; email?: string; active: boolean; recovery: boolean; subject?: string };
export type IdentityData = {
  issuer: string; mode: string; users: IdentityMember[]; providers: { id: string; name: string }[];
  invitations: { id: string; subject: string; expiresAt?: string }[];
  capabilities?: { manageIdentity: boolean; inviteNewIdentity: boolean };
  invitationPolicyError: string | null;
};

/** Existing identity API shared by People account actions and organization sign-in configuration.
 * A form's rejection shows in `error`, as do a failed first load and Try again; a button's failure toasts under `<area>:action`. */
export function useIdentitySettings(orgId: string, area: string, onChanged?: () => Promise<void>) {
  const [data, setData] = useState<IdentityData | null>(null);
  const [error, setError] = useState(''), [notice, setNotice] = useState(''), [busy, setBusy] = useState(false);
  const [reauthenticate, setReauthenticate] = useState(false), [refused, setRefused] = useState(false);
  const operating = useRef(false), alive = useRef(true);
  const base = `/api/v1/identity/${encodeURIComponent(orgId)}`;
  const refresh = useCallback(async () => {
    const value = await request<IdentityData>(base);
    if (alive.current) setData(value);
  }, [base]);
  const readFailed = useCallback((e: unknown, shown: boolean, started: boolean) => {
    if (!alive.current) return;
    const message = userMessage(e, 'Identity settings could not be loaded. Refresh the page.');
    const outcome = failedReadOutcome(e, { shown, started });
    if (outcome === 'toast') toast.warning(message, { id: `${area}:reload` });
    else if (outcome !== 'silent') { setData(null); setError(message); setRefused(outcome === 'refused'); }
  }, [area]);
  useEffect(() => {
    alive.current = true;
    setData(null); setError(''); setNotice(''); setRefused(false);
    void refresh().catch(e => readFailed(e, false, false));
    return () => { alive.current = false; };
  }, [refresh, readFailed]);
  async function act(work: () => Promise<void>, source: 'form' | 'button' = 'form') {
    if (operating.current) return;
    operating.current = true; setBusy(true); setError(''); setNotice('');
    try {
      try { await work(); }
      catch (e) {
        if (e instanceof ApiError && e.code === 'reauthentication_required') { if (alive.current) setReauthenticate(true); return; }
        // With nothing loaded, the only action is Try again: a read the person started.
        if (!data) { readFailed(e, false, true); return; }
        const message = userMessage(e, 'The change could not be completed. Refresh the page.');
        if (source === 'button') toast.error(message, { id: `${area}:action` });
        else if (alive.current) setError(message);
        return;
      }
      // The change took effect; a failed reload only means the screen may be out of date.
      await refresh().catch(e => readFailed(e, true, true));
      await onChanged?.();
    } finally { operating.current = false; if (alive.current) setBusy(false); }
  }
  return { base, data, error, refused, notice, busy, reauthenticate, act, refresh, setNotice, alive };
}
