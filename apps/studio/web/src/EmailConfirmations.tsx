import { useEffect, useRef, useState } from 'react';
import { Mail } from 'lucide-react';
import { request, post } from './api';
import { useAuth } from './auth/AuthBoundary';
import { PageShell } from './components/PageShell';
import { PageContent } from './components/PageContent';
import { PanelContentHeader } from './components/PanelContentHeader';
import { Button } from './components/ui/button';
import { DetailRow } from './components/DetailRow';
import { DividedList } from './components/DividedList';
import { EmptyList } from './components/EmptyList';
import { LoadingPulse } from './components/LoadingPulse';
import { userMessage } from "./api-errors.mjs";
import { runAction } from './run-action';
import { dateAndTime } from './reader-dates.mjs';

type Email = { id: string; digest: string; subject: string; targetTitle: string; sender: string; text: string; expiresAt: string };

export function EmailConfirmations() {
  const { session } = useAuth();
  const [emails, setEmails] = useState<Email[]>([]);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState<{ id: string; decision: 'confirm' | 'decline' } | null>(null);
  const [error, setError] = useState('');
  const generation = useRef(0);
  const [refresh, setRefresh] = useState(0);
  useEffect(() => {
    const current = ++generation.current;
    const abort = new AbortController();
    setEmails([]); setLoading(true); setError(''); setBusy(null);
    request<{ emails: Email[] }>('/api/v1/email-confirmations', { signal: abort.signal })
      .then(result => { if (current === generation.current) setEmails(result.emails); })
      .catch(cause => { if (!abort.signal.aborted && current === generation.current) setError(userMessage(cause)); })
      .finally(() => { if (current === generation.current) setLoading(false); });
    return () => { ++generation.current; abort.abort(); };
  }, [session.user.id, refresh]);
  async function respond(email: Email, decision: 'confirm' | 'decline') {
    if (busy) return;
    const current = generation.current;
    setBusy({ id: email.id, decision });
    try {
      if (await runAction(() => post(`/api/v1/email-confirmations/${encodeURIComponent(email.id)}`, { digest: email.digest, decision }), { toastId: `email-confirmations:${decision}` }) === 'ok' && current === generation.current) setEmails(items => items.filter(item => item.id !== email.id));
    } finally { if (current === generation.current) setBusy(null); }
  }
  if (loading && !emails.length && !error) {
    return <div className="app-shell"><PageShell screenKey="email-confirmations"><PageContent fill><LoadingPulse label="Loading email requests…" /></PageContent></PageShell></div>;
  }
  return <div className="app-shell"><PageShell screenKey="email-confirmations"><PageContent spacing="responsive">
    <PanelContentHeader title="Email requests" actions={<><Button variant="outline" disabled={!!busy || loading} onClick={() => setRefresh(value => value + 1)}>Refresh</Button><Button variant="ghost" onClick={() => { window.location.hash = ''; }}>Back to workspace</Button></>} />
    <p>Email text is sent to your agent only after you confirm it here.</p>
    {/* A failed load shows its error in place of the empty state, never both. */}
    {loading ? <LoadingPulse label="Loading email requests…" /> : !emails.length ? error ? <EmptyList role="alert" message={error} action={{ label: 'Refresh', disabled: !!busy, onClick: () => setRefresh(value => value + 1) }} /> : <EmptyList message="No email requests need confirmation." /> : <DividedList aria-label="Email requests">
      {emails.map(email => <DetailRow key={email.id} icon={<Mail size={18} />} title={email.subject || 'No subject'} meta={`From ${email.sender} · ${email.targetTitle}`} actions={<div className="flex gap-2">
        <Button variant="outline" disabled={!!busy} onClick={() => void respond(email, 'decline')}>{busy?.id === email.id && busy.decision === 'decline' ? 'Declining…' : 'Decline'}</Button>
        <Button disabled={!!busy || Date.parse(email.expiresAt) <= Date.now()} onClick={() => void respond(email, 'confirm')}>{busy?.id === email.id && busy.decision === 'confirm' ? 'Sending…' : 'Send to my agent'}</Button>
      </div>}><div className="whitespace-pre-wrap break-words">{email.text}</div><p className="text-sm text-muted-foreground">Expires {dateAndTime(email.expiresAt)}</p></DetailRow>)}
    </DividedList>}
  </PageContent></PageShell></div>;
}
