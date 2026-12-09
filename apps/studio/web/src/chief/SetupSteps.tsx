import { useState, type ComponentProps, type ReactNode } from 'react';
import { useQueryClient } from '@tanstack/react-query';
import { Check, Code2, Plug } from 'lucide-react';
import { Button } from '../components/ui/button';
import { Badge } from '../components/ui/badge';
import { Item, ItemContent, ItemDescription, ItemTitle } from '../components/ui/item';
import { Dialog, DialogContent, DialogHeader, DialogTitle } from '../components/ui/dialog';
import { PanelContentHeader } from '../components/PanelContentHeader';
import { LocalDevelopmentStep } from '../LocalDevelopmentStep';
import { Providers, type ProvidersHeader } from '../Providers';
import type { FirstRunStatus } from '../first-run';

export const AGENT_STEP = 'Use Hamster from your own agent: start deliveries, follow threads, get updates and work with the team’s decisions.';
const ALWAYS_ON_AGENTS = ['Grok Bot', 'Capy', 'Orca', 'Duet', 'Duo', 'Muse'];

/** Always-on agents get live updates over webhooks, so everything reaches the member in one place. */
function LiveUpdates() {
  return <div className="mb-1 flex flex-wrap items-center gap-1.5 text-xs text-muted-foreground" aria-label="Live updates in always-on agents">
    <span>Live updates in always-on agents:</span>
    {ALWAYS_ON_AGENTS.map(name => <Badge key={name} variant="outline" className="font-normal text-muted-foreground">{name}</Badge>)}
  </div>;
}

function buildStep(status: FirstRunStatus) {
  if (status.hostedCoding) return { ready: true, text: 'Hamster builds the change on the thread with this instance’s built-in coding.' };
  if (status.codingSubscription) return { ready: true, text: 'Hamster builds the change on the thread with your coding subscription.' };
  return { ready: false, text: 'Connect a coding subscription so Hamster can build the change on the thread.' };
}

/** One setup step: its title and status, one line on what it gives, and at most one action at its bottom. */
function SetupStep({ title, status, done, description, detail, action }: { title: string; status: string; done: boolean; description: string; detail?: ReactNode; action?: ReactNode }) {
  return <Item size="sm" className="items-stretch self-stretch px-0">
    <ItemContent className="h-full">
      <ItemTitle className="flex flex-wrap items-center gap-2">{title}<Badge variant={done ? 'secondary' : 'outline'}>{done && <Check aria-hidden="true" />}{status}</Badge></ItemTitle>
      <ItemDescription className="line-clamp-none">{description}</ItemDescription>
      {detail}
      {action}
    </ItemContent>
  </Item>;
}

function StepAction(props: ComponentProps<typeof Button>) {
  return <Button {...props} variant="secondary" size="sm" className="mt-auto self-start" />;
}

/** The Settings subscription screen, unchanged, with its own heading and Add provider action. */
function SubscriptionSetup() {
  const [header, setHeader] = useState<ProvidersHeader | null>(null);
  return <>
    <PanelContentHeader title={typeof header?.title === 'string' || !header ? 'Your coding subscriptions' : header.title} actions={header?.actions} />
    <Providers scope="personal" embedded onHeaderChange={setHeader} />
  </>;
}

export function SetupSteps({ orgId, status, connectGuideUrl }: { orgId: string; status: FirstRunStatus; connectGuideUrl?: string | null }) {
  const queryClient = useQueryClient();
  const [open, setOpen] = useState<'agent' | 'subscription' | null>(null);
  const build = buildStep(status);
  const close = () => { setOpen(null); void queryClient.invalidateQueries({ queryKey: ['first-run'] }); };
  return <>
    <div className="grid items-start gap-3 sm:grid-cols-2" aria-label="Setup">
      <SetupStep title="Connect your agent" done={status.localAgentConnected} status={status.localAgentConnected ? 'Connected' : 'Recommended'} description={AGENT_STEP} detail={<LiveUpdates />}
        action={!status.localAgentConnected && <StepAction onClick={() => setOpen('agent')}><Code2 aria-hidden="true" />Connect your agent</StepAction>} />
      <SetupStep title="Build in Hamster" done={build.ready} status={build.ready ? 'Ready' : 'Needs a subscription'} description={build.text}
        action={!build.ready && <StepAction onClick={() => setOpen('subscription')}><Plug aria-hidden="true" />Connect a subscription</StepAction>} />
    </div>
    <Dialog open={open === 'agent'} onOpenChange={next => { if (!next) close(); }}>
      <DialogContent className="gap-5 p-6 sm:max-w-lg">
        <DialogHeader><DialogTitle className="pr-8 text-base font-semibold">Connect your agent</DialogTitle></DialogHeader>
        <LocalDevelopmentStep orgId={orgId} connectGuideUrl={connectGuideUrl} ourGitAvailable={status.ourGitAvailable} />
      </DialogContent>
    </Dialog>
    <Dialog open={open === 'subscription'} onOpenChange={next => { if (!next) close(); }}>
      <DialogContent className="max-h-[85vh] gap-0 overflow-y-auto p-6 sm:max-w-2xl">
        <DialogTitle className="sr-only">Connect a subscription</DialogTitle>
        <SubscriptionSetup />
      </DialogContent>
    </Dialog>
  </>;
}
