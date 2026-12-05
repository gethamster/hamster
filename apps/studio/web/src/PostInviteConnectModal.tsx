import { useEffect, useRef } from 'react';
import { CheckCircle2, Loader2 } from 'lucide-react';
import { Dialog, DialogContent, DialogHeader, DialogTitle } from './components/ui/dialog';
import { ConnectAgentPanel } from './ConnectAgentPanel';
import { PRODUCT_NAME } from './product-name.mjs';
import type { ConnectClient } from './agent-connections';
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
  mcpUrl,
  connectClients,
  slack,
  connected,
  onPoll,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  orgId: string;
  orgName: string;
  mcpUrl: string;
  connectClients: ConnectClient[];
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

  const title = orgName ? `Connect ${PRODUCT_NAME} to ${orgName}` : `Connect ${PRODUCT_NAME}`;

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-lg p-6 gap-5">
        <DialogHeader>
          <DialogTitle className="pr-8 text-base font-semibold tracking-tight">{title}</DialogTitle>
        </DialogHeader>
        <ConnectAgentPanel
          mcpUrl={mcpUrl}
          connectClients={connectClients}
          slack={slack}
          orgId={orgId}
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
