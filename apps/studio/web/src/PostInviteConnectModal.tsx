import { useEffect, useRef, useState } from 'react';
import { request } from './api';
import { CheckCircle2, Loader2 } from 'lucide-react';
import { Dialog, DialogContent, DialogHeader, DialogTitle } from './components/ui/dialog';
import { ConnectAgentPanel } from './ConnectAgentPanel';
import { PRODUCT_NAME } from './product-name.mjs';
import type { SlackDirectMessages } from './chat';

const POLL_INTERVAL_MS = 3000;

/**
 * Single-view modal shown once right after accepting a team invite (or reopened from the
 * sidebar "Connect your agent" link). One exit (`×`), live connection status footer.
 */
export function PostInviteConnectModal({
  open,
  onOpenChange,
  orgId,
  orgName,
  connectGuideUrl,
  slack,
  connected,
  onPoll,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  orgId: string;
  orgName: string;
  connectGuideUrl?: string | null;
  slack: SlackDirectMessages | null;
  connected: boolean;
  onPoll: () => Promise<void>;
}) {
  const onPollRef = useRef(onPoll);
  onPollRef.current = onPoll;
  const onOpenChangeRef = useRef(onOpenChange);
  onOpenChangeRef.current = onOpenChange;

  useEffect(() => {
    if (!open || connected) return;
    let active = true;
    const poll = () => {
      if (!active || document.hidden) return;
      void onPollRef.current();
    };
    const timer = window.setInterval(poll, POLL_INTERVAL_MS);
    const onVisible = () => {
      if (!document.hidden) poll();
    };
    document.addEventListener('visibilitychange', onVisible);
    return () => {
      active = false;
      window.clearInterval(timer);
      document.removeEventListener('visibilitychange', onVisible);
    };
  }, [open, connected]);

  useEffect(() => {
    if (!open || !connected) return;
    const timer = window.setTimeout(() => onOpenChangeRef.current(false), 1400);
    return () => window.clearTimeout(timer);
  }, [open, connected]);

  // The note the inviter wrote, if any: the invitation email cannot carry it, so it shows here once.
  const [welcome, setWelcome] = useState<{ note: string; inviter?: string | null } | null>(null);
  useEffect(() => {
    if (!open) return;
    let active = true;
    request<{ welcome: { note: string; inviter?: string | null; organizationId?: string } | null }>('/api/v1/identity/me/welcome')
      .then(result => { if (active && result.welcome?.note && (!result.welcome.organizationId || result.welcome.organizationId === orgId)) setWelcome(result.welcome); })
      .catch(() => undefined);
    return () => { active = false; };
  }, [open, orgId]);

  const title = orgName ? `Connect ${PRODUCT_NAME} to ${orgName}` : `Connect ${PRODUCT_NAME}`;

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-lg p-6 gap-5">
        <DialogHeader>
          <DialogTitle className="pr-8 text-base font-semibold tracking-tight">{title}</DialogTitle>
        </DialogHeader>
        {welcome && <figure className="m-0 grid gap-1 rounded-lg border border-border bg-muted/40 p-3 text-sm">
          <figcaption className="text-xs text-muted-foreground">{welcome.inviter ? `A note from ${welcome.inviter}` : 'A note from your team'}</figcaption>
          <blockquote className="m-0 whitespace-pre-wrap wrap-anywhere">{welcome.note}</blockquote>
        </figure>}
        <ConnectAgentPanel
          connectGuideUrl={connectGuideUrl}
          orgName={orgName}
          slack={slack}
          orgId={orgId}
          variant="modal"
        />
        <div
          role="status"
          aria-live="polite"
          className="flex items-center gap-2 border-t border-border pt-3 text-xs text-muted-foreground"
        >
          {connected ? (
            <>
              <CheckCircle2 size={14} aria-hidden="true" className="shrink-0 text-emerald-600 dark:text-emerald-400" />
              <span className="font-medium text-foreground">Connected</span>
            </>
          ) : (
            <>
              <Loader2 size={14} aria-hidden="true" className="shrink-0 animate-spin" />
              <span>Waiting for connection…</span>
            </>
          )}
        </div>
      </DialogContent>
    </Dialog>
  );
}
