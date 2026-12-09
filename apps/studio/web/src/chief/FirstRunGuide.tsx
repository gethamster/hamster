import { useEffect, useState } from 'react';
import { ArrowRight, Check, ChevronDown, Code2, FolderGit2, MessagesSquare } from 'lucide-react';
import { Button } from '../components/ui/button';
import { Card, CardContent, CardHeader } from '../components/ui/card';
import { Item, ItemContent, ItemTitle, ItemDescription } from '../components/ui/item';
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '../components/ui/collapsible';
import { ChiefGitHubCard } from './ChiefGitHubCard';
import { LocalDevelopmentStep } from '../LocalDevelopmentStep';
import type { FirstRunStatus } from '../first-run';

function stored(storage: Storage, key: string) {
  try { return storage.getItem(key) === 'yes'; } catch { return false; }
}
function remember(storage: Storage, key: string) {
  try { storage.setItem(key, 'yes'); } catch { /* Guidance still works without storage. */ }
}

export function FirstRunGuide({ userId, orgId, projectId, status, connectGuideUrl, onSourceSaved, onPlan, onBrowserOnly, busy }: {
  userId: string; orgId: string; projectId: string; status: FirstRunStatus;
  connectGuideUrl?: string | null; onSourceSaved: () => void; onPlan: () => void;
  onBrowserOnly: () => void; busy: boolean;
}) {
  const scope = `studio:first-run:${userId}:${orgId}`;
  const [hidden, setHidden] = useState(() => stored(sessionStorage, `${scope}:hidden`));
  const [expanded, setExpanded] = useState(() => !stored(localStorage, `${scope}:seen`));
  const [step, setStep] = useState<'source' | 'plan' | 'local'>(() => status.sourceConnected ? 'plan' : 'source');
  useEffect(() => { remember(localStorage, `${scope}:seen`); }, [scope]);
  if (hidden) return null;
  return <Card className="mb-6 gap-0 py-0" data-testid="first-run-guide">
    <Collapsible open={expanded} onOpenChange={setExpanded}>
      <CardHeader className="flex flex-wrap items-center justify-between gap-2 py-4">
        <h2 className="m-0 text-sm"><CollapsibleTrigger render={<Button variant="ghost" className="h-auto justify-start gap-2 px-0 hover:bg-transparent" />}>
          <span className="text-sm font-medium">{expanded ? 'Get started with Hamster OSS' : 'Connect local agent'}<ChevronDown className="ml-2 inline size-4" aria-hidden="true" /></span>
        </CollapsibleTrigger></h2>
        <Button variant="ghost" size="xs" className="text-muted-foreground" onClick={() => { remember(sessionStorage, `${scope}:hidden`); setHidden(true); }}>Hide for now</Button>
      </CardHeader>
      <CollapsibleContent>
        <CardContent className="grid gap-4 pb-5">
          {!status.sourceConnected && <Collapsible open={step === 'source'} onOpenChange={open => { if (open) setStep('source'); }}>
            <CollapsibleTrigger render={<Button variant="ghost" className="w-full justify-start px-0" />}><FolderGit2 aria-hidden="true" />Connect your code</CollapsibleTrigger>
            <CollapsibleContent className="pt-2">
              <ChiefGitHubCard orgId={orgId} projectId={projectId} openPicker ourGitCreationAvailable={status.ourGitCreationAvailable} onSaved={() => { onSourceSaved(); setStep('plan'); }} />
            </CollapsibleContent>
          </Collapsible>}
          <Collapsible open={step === 'plan'} onOpenChange={open => { if (open) setStep('plan'); }}>
            <CollapsibleTrigger render={<Button variant="ghost" className="w-full justify-start px-0" />}><MessagesSquare aria-hidden="true" />Plan with Chief</CollapsibleTrigger>
            <CollapsibleContent className="grid gap-3 pt-2 text-sm">
              <p className="m-0 text-muted-foreground">Describe what you want. Chief checks team context, agrees on a plan, and starts a thread.</p>
              <Button variant="secondary" className="justify-self-start" onClick={onPlan}>Plan an idea<ArrowRight aria-hidden="true" /></Button>
            </CollapsibleContent>
          </Collapsible>
          <div className="grid gap-3 sm:grid-cols-2" aria-label="Two ways to build">
            <Item size="sm" className="px-0">
              <ItemContent>
                <ItemTitle>In Hamster</ItemTitle>
                <ItemDescription>{status.hostedCoding ? 'Build in Hamster with this instance’s built-in coding session.' : 'Connect a coding subscription to build in Hamster.'}</ItemDescription>
              </ItemContent>
            </Item>
            <Item size="sm" className="px-0">
              <ItemContent>
                <ItemTitle>On your computer</ItemTitle>
                <ItemDescription>Your agent builds in your checkout, with the team’s plan and decisions.</ItemDescription>
              </ItemContent>
            </Item>
          </div>
          <Collapsible open={step === 'local'} onOpenChange={open => { if (open) setStep('local'); }}>
            <CollapsibleTrigger render={<Button variant="ghost" className="w-full justify-start px-0" />}><Code2 aria-hidden="true" />Build on your computer</CollapsibleTrigger>
            <CollapsibleContent className="pt-2"><LocalDevelopmentStep orgId={orgId} connectGuideUrl={connectGuideUrl} ourGitAvailable={status.ourGitAvailable} /></CollapsibleContent>
          </Collapsible>
          <div className="flex flex-wrap items-center justify-between gap-2 border-t border-border pt-3 text-xs text-muted-foreground">
            {status.sourceConnected ? <span className="flex items-center gap-1.5"><Check className="size-3.5" aria-hidden="true" />Code connected</span> : <span>You can plan while you connect your code.</span>}
            <Button variant="ghost" size="xs" disabled={busy} onClick={onBrowserOnly}>Browser only</Button>
          </div>
        </CardContent>
      </CollapsibleContent>
    </Collapsible>
  </Card>;
}
