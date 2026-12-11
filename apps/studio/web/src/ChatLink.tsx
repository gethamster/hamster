import { useEffect, useState } from 'react';
import { useAuth } from './auth/AuthBoundary';
import { PageShell } from './components/PageShell';
import { PageContent } from './components/PageContent';
import { PanelContentHeader } from './components/PanelContentHeader';
import { Button } from './components/ui/button';
import { LoadingPulse } from './components/LoadingPulse';
import { userMessage } from './api-errors.mjs';
import { confirmChatLink, loadChatLink, type ChatLinkOffer } from './chat';
import { PRODUCT_NAME } from './product-name.mjs';

/**
 * A chat app (Slack first) sent a person a one-time link. The signed-in member sees which chat
 * account it names and confirms; from then on, that chat account asks the team's agent as this member.
 */
export function ChatLink({ token }: { token: string }) {
  const { session } = useAuth();
  const [offer, setOffer] = useState<ChatLinkOffer | null>(null);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const [linked, setLinked] = useState(false);
  const [resumed, setResumed] = useState(false);

  useEffect(() => {
    const controller = new AbortController();
    loadChatLink(token, controller.signal)
      .then(setOffer)
      .catch(cause => { if (!controller.signal.aborted) setError(userMessage(cause)); });
    return () => controller.abort();
  }, [token]);

  async function confirm() {
    setBusy(true); setError('');
    try {
      const result = await confirmChatLink(token);
      setResumed(result.resumed === true);
      setLinked(true);
    }
    catch (cause) { setError(userMessage(cause)); }
    finally { setBusy(false); }
  }

  const back = <Button variant="ghost" onClick={() => { window.location.hash = ''; }}>Back to workspace</Button>;
  if (!offer && !error && !linked) {
    return <div className="app-shell"><PageShell screenKey="chat-link"><PageContent fill><LoadingPulse label="Loading the link…" /></PageContent></PageShell></div>;
  }
  return <div className="app-shell"><PageShell screenKey="chat-link"><PageContent spacing="responsive">
    <PanelContentHeader title={offer ? `Link your ${offer.provider} account` : 'Link a chat account'} actions={back} />
    {linked ? <div className="mx-auto grid w-full max-w-xl gap-4">
      {resumed
        ? <p role="status">Linked. Your message is being answered now.</p>
        : <p role="status">Linked. Go back to {offer?.provider} and send your message again.</p>}
      {offer && <p>{offer.provider} user <b>{offer.userName ?? offer.externalUserId}</b> in workspace <b>{offer.workspaceName ?? offer.workspaceId}</b> now asks your team's agent as you, <b>{session.user.email}</b>, across the projects you can access in {PRODUCT_NAME}.</p>}
      <p className="text-sm text-muted-foreground">{resumed
        ? `Go back to ${offer?.provider ?? 'the chat'} to read the reply.`
        : 'The message that opened this link was not started again.'}</p>
    </div>
      : error ? <p role="alert" className="text-destructive">{error}</p>
      : !offer ? <LoadingPulse label="Loading the link…" />
      : <div className="mx-auto grid w-full max-w-xl gap-4">
        <p>{offer.provider} user <b>{offer.userName ?? offer.externalUserId}</b> in workspace <b>{offer.workspaceName ?? offer.workspaceId}</b> will ask your team's agent as you, <b>{session.user.email}</b>, across the projects you can access in {PRODUCT_NAME}.</p>
        <p className="text-sm text-muted-foreground">Confirm only if you opened this link from your own {offer.provider} account. You can end this later by revoking the {offer.provider} connection under your agent connections.</p>
        <div><Button disabled={busy} onClick={() => void confirm()}>{busy ? 'Linking…' : `Link my ${offer.provider} account`}</Button></div>
      </div>}
  </PageContent></PageShell></div>;
}
