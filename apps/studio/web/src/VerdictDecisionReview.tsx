import { useEffect, useMemo, useState } from 'react';
import { apiSession, isTransientError, request } from './api';
import { userMessage } from './api-errors.mjs';
import { StatusRegion } from './components/StatusRegion';
import { Button } from './components/ui/button';
import type { DocumentView } from './knowledge-types';
import type { VerdictCheck } from './release-changes';
import type { BehaviorReport } from './VerdictBehavior';
import type { DecisionPin } from './VerdictDecisionPicker';
import { decisionBody, decisionReview } from './verdict-decision-review.mjs';

type Review = ReturnType<typeof decisionReview>;
export type VerifiedDecision = { pin: DecisionPin; review: Review; confirm: () => Promise<boolean> };
type Read = { pin: DecisionPin; project: string; signal: AbortSignal; body?: string; error?: unknown };
const unavailable = 'This decision is no longer available at the selected revision. Choose a current decision.';

async function read(project: string, pin: DecisionPin, signal: AbortSignal, pinned: boolean) {
  if (!apiSession()?.projects.some(item => item.id === project)) throw new Error(unavailable);
  const path = '/api/v1/projects/' + encodeURIComponent(project) + '/knowledge/documents/' + encodeURIComponent(pin.id);
  const suffix = pinned ? '?revision=' + encodeURIComponent(pin.revision) : '';
  const view = await request<DocumentView>(path + suffix, { signal, cache: 'no-store' });
  const body = decisionBody(project, pin, view);
  if (!body) throw new Error(unavailable);
  return body;
}

// Verification belongs to the open editor. Reopening a saved draft must read
// the decision again, even if the change and its observations haven't moved.
export function useDecisionReview(project: string, pin: DecisionPin | undefined, checks: VerdictCheck[],
  row: BehaviorReport['differences'][number], from?: 'before' | 'after') {
  const [loaded, setLoaded] = useState<Read>();
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    if (!pin) return;
    const controller = new AbortController();
    const { signal } = controller;
    const state = {project, pin, signal};
    void Promise.all([read(project,pin,signal,true),read(project,pin,signal,false)])
      .then(([body,current]) => {
        if (body !== current) throw new Error(unavailable);
        if (!signal.aborted) setLoaded({...state,body});
      }).catch(error => { if (!signal.aborted) setLoaded({...state,error}); });
    return () => controller.abort();
  }, [project,pin,attempt]);

  const active = pin && loaded?.pin === pin && loaded.project === project && !loaded.signal.aborted ? loaded : undefined;
  const review = useMemo(() => active?.body ? decisionReview(active.body,checks,row,from) : undefined,
    [active?.body,checks,row,from]);
  const verified: VerifiedDecision | undefined = active && review ? {
    pin: active.pin,
    review,
    async confirm() {
      try {
        const body = await read(project,active.pin,active.signal,false);
        if (body !== active.body) throw new Error(unavailable);
        return !active.signal.aborted;
      } catch (error) {
        if (!active.signal.aborted) setLoaded({...active,body:undefined,error});
        return false;
      }
    }
  } : undefined;
  return {verified,error:active?.error,retry:()=>{ setLoaded(undefined); setAttempt(n=>n+1); }};
}

const headings: Record<string,string> = {require:'Required result',preserve:'Preserve',invariant:'Must always hold'};

export function VerdictDecisionReview({ verified, error, retry }: ReturnType<typeof useDecisionReview>) {
  if (error) return <div role="alert" className="grid justify-items-start gap-2">
    {userMessage(error, unavailable)}
    {isTransientError(error) && <Button type="button" size="sm" variant="outline" onClick={retry}>Try again</Button>}
  </div>;
  if (!verified) return <StatusRegion>Checking the decision…</StatusRegion>;
  const {requirements,example,partial} = verified.review;
  return <section aria-label="Draft requirements" className="grid min-w-0 gap-2 wrap-anywhere">
    <h5 className="font-medium">Draft requirements</h5>
    {example && <div className="grid gap-1 text-xs">
      <span className="font-medium">Selected example</span>
      <code className="max-h-20 overflow-auto whitespace-pre-wrap">{JSON.stringify(example.when)} → {JSON.stringify(example.expect)}</code>
      <p className="text-muted-foreground">This example records {Object.keys(example.when).length === 1 ? 'only one input field' : 'only the fields shown'}. Check the other conditions in the decision before using it as a test.</p>
    </div>}
    <ul className="grid min-w-0 gap-2">
      {requirements.map((item,index) => <li key={index} className="grid min-w-0 gap-1 border-l-2 pl-3">
        <p><span className="font-medium">{headings[item.kind]}</span> · <bdi>{item.claim}</bdi></p>
        <p className="text-xs text-muted-foreground">{item.evidence}</p>
        {item.possibleCheck
          ? <p className="text-xs">Possible existing check · <bdi>{item.possibleCheck.claim}</bdi></p>
          : <p className="text-xs">No matching check found.</p>}
      </li>)}
    </ul>
    {partial && <p className="text-xs">This draft omits some text. Read the full decision before sending.</p>}
    <p className="text-xs text-muted-foreground">Chief will check coverage and propose any missing requirements for approval.</p>
  </section>;
}
