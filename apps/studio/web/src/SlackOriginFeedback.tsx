import { useEffect, useState } from 'react';
import { Switch } from './components/ui/switch';
import { toast } from './components/ui/sonner';
import { SettingsRow } from './components/SettingsSection';
import { userMessage } from './api-errors.mjs';
import { loadOriginFeedback, saveOriginFeedback } from './chat';

/**
 * The switch for the Slack feedback loop: threads started from a Slack conversation post
 * screenshots, changes and proposals back there, and feedback replies come back as comments.
 * Turning it off stops both at once.
 */
export function OriginFeedback({ orgId }: { orgId: string }) {
  const [enabled, setEnabled] = useState<boolean | null>(null);
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    const controller = new AbortController();
    loadOriginFeedback(orgId, controller.signal)
      .then(result => setEnabled(result.enabled))
      .catch(() => { if (!controller.signal.aborted) setEnabled(null); });
    return () => controller.abort();
  }, [orgId]);
  async function change(next: boolean) {
    setBusy(true);
    try {
      const saved = await saveOriginFeedback(orgId, next);
      setEnabled(saved.enabled);
      toast.success(saved.enabled ? 'Slack conversations get thread updates again.' : 'Slack conversations no longer get thread updates.');
    } catch (error) {
      toast.error(userMessage(error));
    } finally {
      setBusy(false);
    }
  }
  if (enabled === null) return null;
  return <SettingsRow label="Updates in the starting conversation" controlLayout="inline" htmlFor="slack-origin-feedback"
    description="A thread started from a Slack conversation posts screenshots, changes and proposals there, and feedback replies from linked members become thread comments."
    control={<Switch id="slack-origin-feedback" checked={enabled} disabled={busy} onCheckedChange={next => { void change(next); }} />} />;
}
