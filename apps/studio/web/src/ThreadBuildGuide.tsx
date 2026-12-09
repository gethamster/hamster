import { Code2, ChevronDown } from 'lucide-react';
import type { TeamWorkStatus } from './thread-shapes';
import type { FirstRunStatus } from './first-run';
import { TimelineRow } from './components/TimelineRail';
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from './components/ui/collapsible';
import { Button } from './components/ui/button';
import { LocalDevelopmentStep } from './LocalDevelopmentStep';

const modelName = (id: string) => ({
  'gemini-3-pro-preview': 'Gemini 3 Pro',
  'gemini-3-pro': 'Gemini 3 Pro',
}[id] || id);

/** An observation on the thread's record, never a message from Chief or a model selection. */
export function ThreadBuildGuide({ orgId, status, work, connectGuideUrl, browserOnly = false }: {
  orgId: string; browserOnly?: boolean; status?: FirstRunStatus; work?: TeamWorkStatus | null; connectGuideUrl?: string | null;
}) {
  if (browserOnly || !status || status.localAgentConnected || status.codingSubscription || !work) return null;
  const waiting = work.attention?.waitingFor?.kind === 'coding_subscription';
  const working = work.activity?.kind === 'active';
  // Do not show a prior built-in session's model while another coding harness is running.
  const coding = work.codingAttempts?.some(attempt => ['claude', 'codex', 'cursor'].includes(attempt.harness) && ['running', 'uncertain_launch', 'exited_unobserved', 'cancel_failed'].includes(attempt.state));
  if (!waiting && (!working || coding || !work.codingModel)) return null;
  return <TimelineRow className="mb-5" icon={<Code2 aria-hidden="true" />} data-testid="thread-build-guide">
    <p className="m-0 font-medium">{waiting ? 'Waiting for a coding agent' : `Building with ${modelName(work.codingModel!)}`}</p>
    {waiting ? <div className="grid gap-3">
      <p className="m-0 text-sm text-muted-foreground">Connect a coding subscription, or build with your local agent.</p>
      <Button variant="secondary" className="justify-self-start" nativeButton={false} role="link" render={<a href="#settings/personal-inference" />}>Connect a coding subscription</Button>
      <Collapsible>
        <CollapsibleTrigger render={<Button variant="ghost" size="sm" className="px-0" />}>Build on your computer<ChevronDown aria-hidden="true" /></CollapsibleTrigger>
        <CollapsibleContent className="pt-3"><LocalDevelopmentStep orgId={orgId} connectGuideUrl={connectGuideUrl} ourGitAvailable={status.ourGitAvailable} /></CollapsibleContent>
      </Collapsible>
    </div> : <Collapsible>
      <CollapsibleTrigger render={<Button variant="ghost" size="sm" className="justify-start px-0 text-muted-foreground" />}>Build on your computer instead<ChevronDown aria-hidden="true" /></CollapsibleTrigger>
      <CollapsibleContent className="pt-3"><LocalDevelopmentStep orgId={orgId} connectGuideUrl={connectGuideUrl} ourGitAvailable={status.ourGitAvailable} /></CollapsibleContent>
    </Collapsible>}
  </TimelineRow>;
}
