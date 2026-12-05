import { useEffect, useState } from 'react';
import { Check, Copy, ExternalLink } from 'lucide-react';
import { Button } from './components/ui/button';
import { SlackGlyph } from './components/brand-glyphs';
import { sendOnboardingEvent } from './onboarding-beacon';
import { runAction } from './run-action';
import { PRODUCT_NAME } from './product-name.mjs';
import { buildConnectPrompt, slackConnectLine } from './post-invite-connect.mjs';
import type { SlackDirectMessages } from './chat';

/**
 * Universal 1-prompt connect panel shared between the post-invite modal and
 * Settings → Personal → Agents.
 */
export function ConnectAgentPanel({
  mcpUrl,
  connectGuideUrl,
  orgName,
  slack,
  orgId,
  variant = 'modal',
}: {
  mcpUrl: string;
  connectGuideUrl?: string | null;
  orgName?: string;
  slack?: SlackDirectMessages | null;
  orgId: string;
  variant?: 'modal' | 'settings';
}) {
  const [copied, setCopied] = useState(false);
  const [copyFallback, setCopyFallback] = useState(false);

  const prompt = buildConnectPrompt({ connectGuideUrl, mcpUrl, orgName });

  useEffect(() => {
    setCopied(false);
    setCopyFallback(false);
  }, [prompt]);

  useEffect(() => {
    if (!copied) return;
    const timer = window.setTimeout(() => setCopied(false), 1800);
    return () => window.clearTimeout(timer);
  }, [copied]);

  async function copyPrompt() {
    const outcome = await runAction(() => navigator.clipboard.writeText(prompt), {
      toastId: 'connect:copy-prompt',
      describe: () => {
        setCopyFallback(true);
        return `${PRODUCT_NAME} cannot copy the prompt. Select it and copy it.`;
      },
    });
    if (outcome === 'ok') {
      setCopied(true);
      setCopyFallback(false);
      sendOnboardingEvent('agent_kit_command_copied', { orgId });
    }
  }

  const org = (orgName || '').trim();
  const subtitle =
    variant === 'modal'
      ? `${PRODUCT_NAME} works inside your AI agent — connect it so your agent can read ${org ? `${org}’s` : 'your team’s'} decisions, join threads, and raise changes. Paste this into any agent:`
      : 'Paste this into any agent:';

  const showSlack = Boolean(slack?.installed && !slack.linked);
  const slackLine = showSlack
    ? slackConnectLine({ appName: slack?.appName, workspaceName: slack?.workspaceName })
    : '';

  return (
    <div className="grid grid-cols-1 gap-4 text-sm">
      <p className="text-sm leading-relaxed text-muted-foreground">{subtitle}</p>

      <div className="flex items-start justify-between gap-2 rounded-lg border border-border bg-muted/40 px-3.5 py-3">
        <p
          className="min-w-0 flex-1 select-all font-mono text-[13px] leading-relaxed text-foreground break-words"
          data-testid="connect-prompt-text"
        >
          {prompt}
        </p>
        <Button
          type="button"
          variant="ghost"
          size="icon-sm"
          className="shrink-0 text-muted-foreground hover:text-foreground"
          aria-label={copied ? 'Connect prompt copied' : 'Copy connect prompt'}
          title={copied ? 'Copied' : 'Copy prompt'}
          onClick={() => void copyPrompt()}
        >
          {copied ? (
            <Check size={15} aria-hidden="true" className="text-emerald-600 dark:text-emerald-400" />
          ) : (
            <Copy size={15} aria-hidden="true" />
          )}
        </Button>
      </div>

      {copyFallback && (
        <code
          tabIndex={0}
          aria-label="Connect prompt"
          className="block max-w-full whitespace-pre-wrap break-all rounded-lg border border-border bg-muted/40 p-2.5 font-mono text-xs select-all"
        >
          {prompt}
        </code>
      )}

      {showSlack && (
        <div className="flex flex-wrap items-center justify-between gap-3 border-t border-border pt-3.5 text-xs text-muted-foreground">
          <div className="flex min-w-0 flex-1 items-center gap-2">
            <span className="shrink-0 text-foreground/80">
              <SlackGlyph size={14} />
            </span>
            <span className="min-w-0 leading-relaxed">{slackLine}</span>
          </div>
          {slack?.openInSlackUrl && (
            <Button
              variant="secondary"
              size="sm"
              className="shrink-0"
              render={<a href={slack.openInSlackUrl} target="_blank" rel="noopener noreferrer" />}
            >
              Open Slack
              <ExternalLink size={13} aria-hidden="true" />
            </Button>
          )}
        </div>
      )}
    </div>
  );
}
