import { ArrowRight } from "lucide-react";
import { Button } from "./components/ui/button";
import { ConnectAgentPanel } from "./ConnectAgentPanel";

export function LocalDevelopmentStep({ orgId, connectGuideUrl, ourGitAvailable }: {
  orgId: string; connectGuideUrl?: string | null; ourGitAvailable: boolean;
}) {
  return <div className="grid gap-3 text-sm">
    <p className="m-0 text-muted-foreground">Connect your agent and install the kit to join threads and raise changes.</p>
    <ConnectAgentPanel orgId={orgId} connectGuideUrl={connectGuideUrl} variant="settings" />
    {ourGitAvailable && <p className="m-0 text-xs text-muted-foreground">Signs Git in to your instance’s repositories.</p>}
    <p className="m-0 text-xs text-muted-foreground">Use MCP events or a webhook for updates from teammates and on your work.</p>
    <Button variant="link" size="sm" className="justify-self-start px-0" nativeButton={false} role="link" render={<a href="#settings/agents?section=updates" />}>Set up updates<ArrowRight aria-hidden="true" /></Button>
  </div>;
}
