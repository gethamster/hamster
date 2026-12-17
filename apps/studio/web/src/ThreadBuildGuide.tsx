import { Code2 } from 'lucide-react';
import type { TeamWorkStatus } from './thread-shapes';
import type { FirstRunStatus } from './first-run';
import { TimelineRow } from './components/TimelineRail';
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from './components/ui/collapsible';
import { Button } from './components/ui/button';
import { LocalDevelopmentStep } from './LocalDevelopmentStep';
import { SetupDisclosure } from './components/SetupDisclosure';
import { Shimmer } from './components/Shimmer';

const modelName = (id: string) => ({
  'gemini-3-pro-preview': 'Gemini 3 Pro',
  'gemini-3-pro': 'Gemini 3 Pro',
}[id] || id);

/** An observation on the thread's record, never a message from Chief or a model selection. `moving` (the thread's work
 * is moving now) shimmers "Building with …". */
export function ThreadBuildGuide({ orgId, status, work, connectGuideUrl, browserOnly = false, moving = false }: {
  orgId: string; browserOnly?: boolean; status?: FirstRunStatus; work?: TeamWorkStatus | null; connectGuideUrl?: string | null; moving?: boolean;
}) {
  if (browserOnly || !status || status.localAgentConnected || status.codingSubscription || !work) return null;
  const waiting = work.attention?.waitingFor?.kind === 'coding_subscription';
  const working = work.activity?.kind === 'active';
  // Do not show a prior built-in session's model while another coding harness is running.
  const coding = work.codingAttempts?.some(attempt => ['claude', 'codex', 'cursor'].includes(attempt.harness) && ['running', 'uncertain_launch', 'exited_unobserved', 'cancel_failed'].includes(attempt.state));
  if (!waiting && (!working || coding || !work.codingModel)) return null;
  return <TimelineRow className="mb-5" icon={<Code2 aria-hidden="true" />} data-testid="thread-build-guide">
    <p className="m-0 font-medium"><Shimmer active={!waiting && moving}>{waiting ? 'Waiting for a coding agent' : `Building with ${modelName(work.codingModel!)}`}</Shimmer></p>
    {waiting ? <div className="grid gap-3">
      <p className="m-0 text-sm text-muted-foreground">Connect a coding subscription, or build with your local agent.</p>
      <Button variant="secondary" className="justify-self-start" nativeButton={false} role="link" render={<a href="#settings/personal-inference" />}>Connect a coding subscription</Button>
      <Collapsible className="mt-2">
        <CollapsibleTrigger render={<SetupDisclosure />}>Build on your computer</CollapsibleTrigger>
        <CollapsibleContent className="pt-3"><LocalDevelopmentStep orgId={orgId} connectGuideUrl={connectGuideUrl} ourGitAvailable={status.ourGitAvailable} /></CollapsibleContent>
      </Collapsible>
    </div> : <Collapsible className="mt-2">
      <CollapsibleTrigger render={<SetupDisclosure className="text-muted-foreground" />}>Build on your computer instead</CollapsibleTrigger>
      <CollapsibleContent className="pt-3"><LocalDevelopmentStep orgId={orgId} connectGuideUrl={connectGuideUrl} ourGitAvailable={status.ourGitAvailable} /></CollapsibleContent>
    </Collapsible>}
  </TimelineRow>;
}
