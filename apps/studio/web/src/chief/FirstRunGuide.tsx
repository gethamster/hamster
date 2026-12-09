import { useEffect, useState } from 'react';
import { ArrowRight, Check, ChevronDown, Code2, FolderGit2, MessagesSquare, Plug } from 'lucide-react';
import { Button } from '../components/ui/button';
import { Card, CardContent, CardHeader } from '../components/ui/card';
import { Item, ItemContent, ItemTitle, ItemDescription } from '../components/ui/item';
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '../components/ui/collapsible';
import { ChiefGitHubCard } from './ChiefGitHubCard';
import { LocalDevelopmentStep } from '../LocalDevelopmentStep';
import type { FirstRunStatus } from '../first-run';
import { START_THREAD_DESCRIPTION } from './first-run-copy';
import { SetupDisclosure } from '../components/SetupDisclosure';

function stored(storage: Storage, key: string) {
  try { return storage.getItem(key) === 'yes'; } catch { return false; }
}
function remember(storage: Storage, key: string) {
  try { storage.setItem(key, 'yes'); } catch { /* Guidance still works without storage. */ }
}

export function FirstRunGuide({ userId, orgId, projectId, status, connectGuideUrl, onSourceSaved, onStartThread, onBrowserOnly, onHide, busy }: {
  userId: string; orgId: string; projectId: string; status: FirstRunStatus;
  connectGuideUrl?: string | null; onSourceSaved: () => void; onStartThread: () => void;
  onBrowserOnly: () => void; onHide: () => void; busy: boolean;
}) {
  const scope = `studio:first-run:${userId}:${orgId}`;
  const [expanded, setExpanded] = useState(() => !stored(localStorage, `${scope}:seen`));
  const [step, setStep] = useState<'source' | 'thread' | 'local'>(() => status.sourceConnected ? 'thread' : 'source');
  useEffect(() => { remember(localStorage, `${scope}:seen`); }, [scope]);
  const activeStep = status.sourceConnected && step === 'source' ? 'thread' : step;
  return <Card className="mb-6 gap-0 py-0" data-testid="first-run-guide">
    <Collapsible open={expanded} onOpenChange={setExpanded}>
      <CardHeader className="flex flex-wrap items-center justify-between gap-2 py-4">
        <div className="flex items-center gap-2">
          <h2 className="m-0 text-sm font-medium">{expanded ? 'Get started with Hamster OSS' : 'Connect local agent'}</h2>
          <CollapsibleTrigger aria-label={expanded ? 'Collapse setup guide' : 'Expand setup guide'} render={<Button variant="ghost" size="icon-xs" />}>
            <ChevronDown className={expanded ? 'rotate-180' : ''} aria-hidden="true" />
          </CollapsibleTrigger>
        </div>
        <Button variant="ghost" size="xs" className="text-muted-foreground" onClick={onHide}>Hide for now</Button>
      </CardHeader>
      <CollapsibleContent>
        <CardContent className="grid gap-4 pb-5">
          {!status.sourceConnected && <Collapsible open={activeStep === 'source'} onOpenChange={open => { if (open) setStep('source'); }}>
            <CollapsibleTrigger render={<SetupDisclosure />}><FolderGit2 aria-hidden="true" />Connect your code</CollapsibleTrigger>
            <CollapsibleContent className="pt-2">
              <ChiefGitHubCard orgId={orgId} projectId={projectId} openPicker ourGitCreationAvailable={status.ourGitCreationAvailable} onSaved={() => { onSourceSaved(); setStep('thread'); }} />
            </CollapsibleContent>
          </Collapsible>}
          <Collapsible open={activeStep === 'thread'} onOpenChange={open => { if (open) setStep('thread'); }}>
            <CollapsibleTrigger render={<SetupDisclosure />}><MessagesSquare aria-hidden="true" />Start a thread</CollapsibleTrigger>
            <CollapsibleContent className="grid gap-3 pt-2 text-sm">
              <p className="m-0 text-muted-foreground">{START_THREAD_DESCRIPTION}</p>
              <Button variant="secondary" className="justify-self-start" onClick={onStartThread}>Describe the idea<ArrowRight aria-hidden="true" /></Button>
            </CollapsibleContent>
          </Collapsible>
          <Collapsible open={activeStep === 'local'} onOpenChange={open => setStep(open ? 'local' : 'thread')}>
            <div className="grid items-start gap-3 sm:grid-cols-2" aria-label="Two ways to build">
              <Item size="sm" className="items-start px-0">
                <ItemContent>
                  <ItemTitle>In Hamster</ItemTitle>
                  <ItemDescription className="line-clamp-none">{status.hostedCoding ? 'Ready: builds on the thread with this instance’s built-in coding session.' : status.codingSubscription ? 'Ready: builds on the thread with your coding subscription.' : 'Builds on the thread with your coding subscription.'}</ItemDescription>
                  {!status.hostedCoding && !status.codingSubscription && <Button variant="link" size="sm" className="self-start px-0" nativeButton={false} role="link" render={<a href="#settings/personal-inference" />}><Plug aria-hidden="true" />Connect a subscription<ArrowRight aria-hidden="true" /></Button>}
                </ItemContent>
              </Item>
              <Item size="sm" className="items-start px-0">
                <ItemContent>
                  <ItemTitle>On your computer</ItemTitle>
                  <ItemDescription className="line-clamp-none">Your agent builds in your checkout, with the team’s threads and decisions.</ItemDescription>
                  <CollapsibleTrigger render={<Button variant="link" size="sm" className="self-start px-0" />}><Code2 aria-hidden="true" />Connect your agent<ChevronDown className="group-aria-expanded/button:rotate-180" aria-hidden="true" /></CollapsibleTrigger>
                </ItemContent>
              </Item>
              <CollapsibleContent className="rounded-lg border border-border p-3 sm:col-start-2"><LocalDevelopmentStep orgId={orgId} connectGuideUrl={connectGuideUrl} ourGitAvailable={status.ourGitAvailable} /></CollapsibleContent>
            </div>
          </Collapsible>
          <div className="flex flex-wrap items-center justify-between gap-2 border-t border-border pt-3 text-xs text-muted-foreground">
            {status.sourceConnected ? <span className="flex items-center gap-1.5"><Check className="size-3.5" aria-hidden="true" />Code connected</span> : <span />}
            <Button variant="ghost" size="xs" disabled={busy} onClick={onBrowserOnly}>Browser only</Button>
          </div>
        </CardContent>
      </CollapsibleContent>
    </Collapsible>
  </Card>;
}
