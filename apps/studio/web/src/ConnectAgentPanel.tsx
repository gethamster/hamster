import { useEffect, useState, type ReactNode } from 'react';
import { Check, Copy, ExternalLink, Plug } from 'lucide-react';
import { Button } from './components/ui/button';
import { CopyValue } from './components/CopyValue';
import {
  AntigravityGlyph,
  ClaudeGlyph,
  CursorGlyph,
  OpenAIGlyph,
  SlackGlyph,
} from './components/brand-glyphs';
import { sendOnboardingEvent } from './onboarding-beacon';
import { runAction } from './run-action';
import { PRODUCT_NAME } from './product-name.mjs';
import { slackLinkHint } from './post-invite-connect.mjs';
import type { ConnectClient } from './agent-connections';
import type { SlackDirectMessages } from './chat';

function clientGlyph(id: string): ReactNode {
  switch (id) {
    case 'cursor':
      return <CursorGlyph size={16} />;
    case 'claude-code':
      return <ClaudeGlyph size={16} />;
    case 'codex':
      return <OpenAIGlyph size={16} />;
    case 'antigravity':
      return <AntigravityGlyph size={16} />;
    default:
      return <Plug size={16} aria-hidden="true" />;
  }
}

/**
 * Compact, single-view connect panel shared between the post-invite modal and
 * Settings → Personal → Agents. Renders only server-generated client connect entries.
 */
export function ConnectAgentPanel({
  mcpUrl,
  connectClients,
  slack,
  orgId,
  showMcpUrlRow = true,
}: {
  mcpUrl: string;
  connectClients: ConnectClient[];
  slack?: SlackDirectMessages | null;
  orgId: string;
  /** Settings → Agents already renders the MCP server row above; pass false to avoid repeating it. */
  showMcpUrlRow?: boolean;
}) {
  const [copiedId, setCopiedId] = useState<string | null>(null);
  const [fallbackClient, setFallbackClient] = useState<ConnectClient | null>(null);

  useEffect(() => {
    if (!copiedId) return;
    const timer = window.setTimeout(() => setCopiedId(null), 1800);
    return () => window.clearTimeout(timer);
  }, [copiedId]);

  async function copyClientValue(client: ConnectClient) {
    const outcome = await runAction(() => navigator.clipboard.writeText(client.value), {
      toastId: `connect:copy-${client.id}`,
      describe: () => {
        setFallbackClient(client);
        return `${PRODUCT_NAME} cannot copy the ${client.name} command. Select it below and copy it.`;
      },
    });
    if (outcome === 'ok') {
      setCopiedId(client.id);
      setFallbackClient(null);
      sendOnboardingEvent('agent_kit_command_copied', { orgId });
    }
  }

  const showSlack = Boolean(slack?.installed && !slack.linked);
  const slackAppName = slack?.appName?.trim() || PRODUCT_NAME;
  const slackHeading = slack?.workspaceName
    ? `Or use ${slackAppName} in ${slack.workspaceName}`
    : `Or use ${slackAppName} in Slack`;

  return (
    <div className="grid grid-cols-1 gap-4 text-sm">
      {showMcpUrlRow && (
        <div className="grid gap-1.5">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <span className="font-medium text-foreground">MCP server URL</span>
            <span className="text-xs text-muted-foreground">Claude, ChatGPT, Grok, and Grok Bot</span>
          </div>
          <CopyValue
            value={mcpUrl}
            label="MCP server URL"
            toastId="connect:copy-mcp-url"
            onCopy={() => sendOnboardingEvent('agent_kit_command_copied', { orgId })}
          />
        </div>
      )}

      {connectClients.length > 0 && (
        <div className="grid grid-cols-1 gap-2 sm:grid-cols-2" role="group" aria-label="Connect an AI agent">
          {connectClients.map(client => {
            const copied = copiedId === client.id;
            const cardClass =
              'flex min-w-0 items-start justify-between gap-3 rounded-lg border border-border bg-surface-panel px-3 py-2.5 text-left transition-colors hover:bg-muted/60 focus-visible:outline-2 focus-visible:outline-offset-2';
            if (client.kind === 'deeplink') {
              return (
                <a
                  key={client.id}
                  href={client.value}
                  className={cardClass}
                  onClick={() => sendOnboardingEvent('agent_kit_command_copied', { orgId })}
                >
                  <span className="flex min-w-0 items-start gap-2.5">
                    <span className="mt-0.5 shrink-0 text-foreground">{clientGlyph(client.id)}</span>
                    <span className="grid min-w-0 gap-0.5">
                      <span className="font-medium text-foreground">{client.name}</span>
                      <span className="truncate text-xs text-muted-foreground">{client.detail}</span>
                    </span>
                  </span>
                  <ExternalLink size={14} aria-hidden="true" className="mt-1 shrink-0 text-muted-foreground" />
                </a>
              );
            }
            return (
              <button
                key={client.id}
                type="button"
                className={cardClass}
                aria-label={copied ? `${client.name} copied` : `${client.actionLabel} for ${client.name}`}
                onClick={() => void copyClientValue(client)}
              >
                <span className="flex min-w-0 items-start gap-2.5">
                  <span className="mt-0.5 shrink-0 text-foreground">{clientGlyph(client.id)}</span>
                  <span className="grid min-w-0 gap-0.5">
                    <span className="font-medium text-foreground">{client.name}</span>
                    <span className="truncate text-xs text-muted-foreground">
                      {copied ? 'Copied to clipboard' : client.detail}
                    </span>
                  </span>
                </span>
                {copied ? (
                  <Check size={14} aria-hidden="true" className="mt-1 shrink-0 text-foreground" />
                ) : (
                  <Copy size={14} aria-hidden="true" className="mt-1 shrink-0 text-muted-foreground" />
                )}
              </button>
            );
          })}
        </div>
      )}

      {fallbackClient && (
        <div className="grid gap-1">
          <span className="text-xs font-medium text-muted-foreground">{fallbackClient.name}</span>
          <code
            tabIndex={0}
            aria-label={`${fallbackClient.name} setup`}
            className="block max-w-full whitespace-pre-wrap break-all rounded-lg border border-border bg-muted/40 p-2.5 font-mono text-xs select-all"
          >
            {fallbackClient.value}
          </code>
        </div>
      )}

      {showSlack && (
        <div className="flex flex-wrap items-center justify-between gap-3 rounded-lg border border-border bg-muted/30 px-3 py-2.5">
          <div className="flex min-w-0 flex-1 items-start gap-2.5">
            <span className="mt-0.5 shrink-0 text-foreground">
              <SlackGlyph size={16} />
            </span>
            <div className="grid min-w-0 gap-0.5">
              <span className="font-medium text-foreground">{slackHeading}</span>
              <span className="text-xs text-muted-foreground">{slackLinkHint(slack?.appName)}</span>
            </div>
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
