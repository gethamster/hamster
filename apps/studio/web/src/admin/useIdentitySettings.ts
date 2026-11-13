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
 * A form's rejection shows in `error`, as does a failed first load or Try again; a button passes its own `toastId`, as `Mutate` does. */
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
    // `admin:reload`, as OrganizationAdmin's: People reloads both after one change, and the change shows one warning.
    if (outcome === 'toast') toast.warning('Changes saved, but the latest identity settings could not be loaded. Refresh the page.', { id: 'admin:reload' });
    else { setData(null); setError(userMessage(e, 'Identity settings could not be loaded. Refresh the page.')); setRefused(outcome === 'refused'); }
  }, []);
  useEffect(() => {
    alive.current = true;
    setData(null); setError(''); setNotice(''); setRefused(false);
    void refresh().catch(e => readFailed(e, false, false));
    return () => { alive.current = false; };
  }, [refresh, readFailed]);
  /** `work` may return its success sentence; it is toasted only once every reload after the change has loaded. */
  async function act(work: () => Promise<string | void>, { toastId }: { toastId?: string } = {}) {
    if (operating.current) return;
    operating.current = true; setBusy(true); setError(''); setNotice('');
    try {
      let saved: string | void;
      try { saved = await work(); }
      catch (e) {
        if (e instanceof ApiError && e.code === 'reauthentication_required') { if (alive.current) setReauthenticate(true); return; }
        const message = userMessage(e, 'The change could not be completed. Refresh the page.');
        if (toastId) toast.error(message, { id: toastId });
        else if (alive.current) setError(message);
        return;
      }
      if (toastId) toast.dismiss(toastId);
      const loaded = await refresh().then(() => true, e => { readFailed(e, true, true); return false; });
      if (await onChanged?.() !== false && loaded && saved) toast.success(saved, { id: 'identity:saved' });
    } finally { operating.current = false; if (alive.current) setBusy(false); }
  }
  const retry = () => { setError(''); void refresh().catch(e => readFailed(e, false, true)); };
  return { base, data, error, refused, notice, busy, reauthenticate, act, retry, setNotice, alive };
}
