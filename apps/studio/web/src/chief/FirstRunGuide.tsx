import { useEffect, useState } from 'react';
import { Check, ChevronDown, FolderGit2 } from 'lucide-react';
import { Button } from '../components/ui/button';
import { Card, CardContent, CardHeader } from '../components/ui/card';
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '../components/ui/collapsible';
import { ChiefGitHubCard } from './ChiefGitHubCard';
import { SetupSteps } from './SetupSteps';
import type { FirstRunStatus } from '../first-run';
import { START_THREAD_DESCRIPTION } from './first-run-copy';
import { SetupDisclosure } from '../components/SetupDisclosure';

function stored(storage: Storage, key: string) {
  try { return storage.getItem(key) === 'yes'; } catch { return false; }
}
function remember(storage: Storage, key: string) {
  try { storage.setItem(key, 'yes'); } catch { /* Guidance still works without storage. */ }
}

export function FirstRunGuide({ userId, orgId, projectId, status, connectGuideUrl, defaultExpanded = false, onSourceSaved, onBrowserOnly, onHide, busy }: {
  userId: string; orgId: string; projectId: string; status: FirstRunStatus;
  connectGuideUrl?: string | null; defaultExpanded?: boolean; onSourceSaved: () => void;
  onBrowserOnly: () => void; onHide: () => void; busy: boolean;
}) {
  const scope = `studio:first-run:${userId}:${orgId}`;
  const [expanded, setExpanded] = useState(() => defaultExpanded || !stored(localStorage, `${scope}:seen`));
  const [step, setStep] = useState<'source' | null>(() => status.sourceConnected ? null : 'source');
  // A Save keeps its confirmation and Continue with Chief on screen until the person moves on,
  // though the setup read that follows already says the code is connected.
  const [confirming, setConfirming] = useState(false);
  useEffect(() => { remember(localStorage, `${scope}:seen`); }, [scope]);
  const activeStep = status.sourceConnected && step === 'source' && !confirming ? null : step;
  const continueWithChief = () => {
    setConfirming(false);
    setStep(null);
    onSourceSaved();
    document.getElementById('system-message')?.focus();
  };
  return <Card className="mt-1 mb-6 gap-0 py-0" data-testid="first-run-guide">
    <Collapsible open={expanded} onOpenChange={setExpanded}>
      <CardHeader className="flex flex-wrap items-center justify-between gap-2 py-4">
        <div className="flex items-center gap-2">
          <h2 className="m-0 text-sm font-medium">Get started with Hamster OSS</h2>
          <CollapsibleTrigger aria-label={expanded ? 'Collapse setup guide' : 'Expand setup guide'} render={<Button variant="ghost" size="icon-xs" />}>
            <ChevronDown className={expanded ? 'rotate-180' : ''} aria-hidden="true" />
          </CollapsibleTrigger>
        </div>
        <Button variant="ghost" size="xs" className="text-muted-foreground" onClick={onHide}>Hide for now</Button>
      </CardHeader>
      <CollapsibleContent>
        <CardContent className="grid gap-4 pb-5">
          {(!status.sourceConnected || confirming) && <Collapsible open={activeStep === 'source'} onOpenChange={open => { setStep(open ? 'source' : null); if (!open) setConfirming(false); }}>
            <CollapsibleTrigger render={<SetupDisclosure />}><FolderGit2 aria-hidden="true" />Connect your code</CollapsibleTrigger>
            <CollapsibleContent className="pt-2">
              <ChiefGitHubCard orgId={orgId} projectId={projectId} openPicker ourGitCreationAvailable={status.ourGitCreationAvailable} onSelectionSaved={() => setConfirming(true)} onSaved={continueWithChief} />
            </CollapsibleContent>
          </Collapsible>}
          <p className="m-0 text-sm text-muted-foreground">{START_THREAD_DESCRIPTION}</p>
          <SetupSteps orgId={orgId} status={status} connectGuideUrl={connectGuideUrl} />
          <div className="flex flex-wrap items-center justify-between gap-2 border-t border-border pt-3 text-xs text-muted-foreground">
            {status.sourceConnected ? <span className="flex items-center gap-1.5"><Check className="size-3.5" aria-hidden="true" />Code connected</span> : <span />}
            <Button variant="ghost" size="xs" disabled={busy} onClick={onBrowserOnly}>Browser only</Button>
          </div>
        </CardContent>
      </CollapsibleContent>
    </Collapsible>
  </Card>;
}
