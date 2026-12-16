import { useState } from 'react';
import { StatusPill } from './components/StatusPill';
import { ChevronDown, Circle, CircleAlert, CircleCheck, CircleX, LockKeyhole } from 'lucide-react';
import { Button } from './components/ui/button';
import { Card } from './components/ui/card';
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from './components/ui/collapsible';
import { ApiError, command } from './api';
import { userMessage } from './api-errors.mjs';
import type { ReleaseChange, VerdictCheck as Check } from './release-changes';
import { latencyComparison } from './verdict-measurement.mjs';

const special = {
  stale_contract: 'Out of date', stale_head: 'Out of date', error: 'Error',
  unavailable: 'Unavailable', not_installed: 'Unavailable', no_contract: 'No contract',
  insufficient_evidence: 'Insufficient evidence', running: 'Running',
} as const;

function result(check: Check) {
  if (check.state === 'failed') return 'Failed';
  if (check.missingToolchain || check.unavailable) return 'Unavailable';
  if (check.verdictStatus) return special[check.verdictStatus] ?? 'Error';
  if (check.evidence?.some(item => item.observation.reason_code === 'evidence_unavailable')) return 'Insufficient evidence';
  if (check.state === 'passed') return 'Passed';
  return check.obligationState ? 'Needs evidence' : 'Not run';
}

const order = ['Failed', 'Out of date', 'Error', 'Unavailable', 'No contract', 'Insufficient evidence', 'Needs evidence', 'Running', 'Not run', 'Passed'];

/** Keep actual failures visible ahead of missing evidence in either mode. */
function orderedChecks(change: ReleaseChange) {
  return change.checks.filter(c => c.reportOnly).sort((a, b) => order.indexOf(result(a)) - order.indexOf(result(b)));
}

export function VerdictFooter({ change, stale }: { change: ReleaseChange; stale: boolean }) {
  const first = orderedChecks(change)[0];
  const status = stale ? 'Out of date' : result(first);
  const tone = status === 'Passed' ? 'done' : status === 'Running' || status === 'Not run' ? 'waiting' : 'attention';
  return <StatusPill tone={tone}>{status === 'Failed' ? 'Needs you' : status}</StatusPill>;
}

function ResultIcon({ label }: { label: string }) {
  if (label === 'Passed') return <CircleCheck aria-hidden size={14} className="text-success" />;
  if (label === 'Failed') return <CircleX aria-hidden size={14} className="text-destructive" />;
  if (label === 'Running' || label === 'Not run') return <Circle aria-hidden size={14} className="text-muted-foreground" />;
  return <CircleAlert aria-hidden size={14} className="text-warning" />;
}

export function VerdictMode({ project, enforce }: { project: string; enforce: boolean }) {
  return <p className="flex flex-wrap gap-x-3 gap-y-1 text-xs text-muted-foreground">
    {enforce ? 'Verdict is set to enforce.' : 'Verdict is set to report-only.'}
    <a className="text-foreground underline decoration-border underline-offset-3 hover:decoration-current"
      href={`#settings/projects/${encodeURIComponent(project)}/variables`}>Manage in Verdict settings</a>
  </p>;
}

function Findings({ check }: { check: Check }) {
  return <div className="grid min-w-0 gap-2 pb-3 text-sm wrap-anywhere">
    {check.verdictFreeze && <p className="text-xs text-muted-foreground">
      {check.verdictSource === 'chief_request' ? 'Chief handoff' : 'Accepted scope'} · Frozen before coding
    </p>}
    {check.explanation && <p><strong>Claim</strong> · {check.explanation}</p>}
    {check.state === 'failed' && check.falsifier && <p><strong>Falsifier</strong> · {check.falsifier}</p>}
    {check.output && !check.evidence?.length && <pre className="whitespace-pre-wrap rounded-md bg-muted p-3">{check.output}</pre>}
    {check.evidence?.map(item => {
      const id = `verdict-evidence-${check.verdictFreeze ? 'scope-' : ''}${check.verdictId}-${item.id}`;
      const obs = item.observation;
      return <div key={item.id} id={id} className="grid min-w-0 gap-2">
        <p className="text-xs text-muted-foreground">
          <a href={`#${id}`} onClick={event => { event.preventDefault(); document.getElementById(id)?.scrollIntoView({ block: 'nearest' }); }}>Evidence #{item.id}</a>
          {item.procedure_id && ` · ${item.procedure_id}`}{obs.exit_code != null && ` · exit ${obs.exit_code}`}{item.collection_status && ` · ${item.collection_status}`}
        </p>
        {obs.note && <p>{obs.note}</p>}
        {obs.measurement && <p>{latencyComparison(obs.measurement) ?? 'Measurement unavailable.'}</p>}
        {obs.output_tail && <pre className="whitespace-pre-wrap rounded-md bg-muted p-3">{obs.output_tail}</pre>}
        {item.limitations?.map((limitation, index) => <p key={index} className="text-xs text-muted-foreground">{limitation}</p>)}
      </div>;
    })}
    {check.explanation && !check.evidence?.length && !check.output && <p>No evidence was weighed for this obligation.</p>}
    {check.contractHash && <details className="text-xs text-muted-foreground">
      <summary className="cursor-pointer">Contract digest</summary>
      <code className="break-all">{check.contractHash}</code>
      {check.verdictFreeze && check.verdictScope && <dl className="mt-2 grid gap-1">
        {check.verdictRevision && <><dt>Accepted revision</dt><dd className="break-all font-mono">{check.verdictRevision}</dd></>}
        <dt>Scope SHA-256</dt><dd className="break-all font-mono">{check.verdictScope}</dd>
        <dt>Freeze receipt</dt><dd className="break-all font-mono">{check.verdictFreeze}</dd>
      </dl>}
    </details>}
  </div>;
}

function Obligation({ check }: { check: Check }) {
  const label = result(check);
  return <Collapsible className="min-w-0 border-t">
    <CollapsibleTrigger className="group flex min-h-11 w-full cursor-pointer items-center gap-2 py-2 text-left sm:min-h-9">
      <span className={`inline-flex items-center gap-1 text-xs ${label === 'Failed' ? 'text-destructive' : label === 'Passed' ? 'text-success' : 'text-muted-foreground'}`}><ResultIcon label={label} />{label}</span>
      <span className="min-w-0 flex-1 text-sm wrap-anywhere">{check.name}</span>
      <ChevronDown aria-hidden size={14} className="shrink-0 text-muted-foreground group-aria-expanded:rotate-180" />
    </CollapsibleTrigger>
    <CollapsibleContent><Findings check={check} /></CollapsibleContent>
  </Collapsible>;
}

function RequestEvidence({ change }: { change: ReleaseChange }) {
  const [step, setStep] = useState<'ready' | 'confirm' | 'sending' | 'sent'>('ready');
  const [error, setError] = useState('');
  if (!change.threadId || ['merged', 'rejected', 'closed'].includes(change.state)) return null;
  async function request() {
    if (step !== 'confirm' || !change.threadId) return;
    setStep('sending');
    setError('');
    try {
      await command(change.threadId, undefined, 'message', {
        text: `Please run Verdict again on the clean revision ${change.headSha} of ${change.repository} against the current contract and record fresh evidence. Do not edit, approve or merge the change.`,
      });
      setStep('sent');
    } catch (failure) {
      if (failure instanceof ApiError && failure.stored) {
        setStep('sent');
        setError(failure.message);
      } else {
        setStep('confirm');
        setError(userMessage(failure));
      }
    }
  }
  if (step === 'sent') return error ? <p role="alert">{error}</p>
    : <p role="status" className="text-xs text-muted-foreground">Fresh evidence requested on the thread.</p>;
  if (step === 'ready') return <Button variant="outline" size="sm" className="w-fit max-sm:min-h-11" onClick={() => setStep('confirm')}>Try again</Button>;
  return <div className="grid gap-2 text-sm">
    <p>Ask the thread to run Verdict again on {change.headSha.slice(0, 7)}?</p>
    {error && <p role="alert">{error}</p>}
    <div className="flex flex-wrap gap-2">
      <Button size="sm" disabled={step === 'sending'} onClick={() => void request()}>Get fresh evidence</Button>
      <Button size="sm" variant="ghost" disabled={step === 'sending'} onClick={() => setStep('ready')}>Cancel</Button>
    </div>
  </div>;
}

export function VerdictEvidence({ change, project, onOpen, screenshots, stale }: {
  change: ReleaseChange; project: string; onOpen?: () => void; screenshots: number; stale: boolean;
}) {
  const [all, setAll] = useState(false);
  const checks = orderedChecks(change);
  const first = checks[0];
  if (!first) return null;
  const enforce = first.verdictMode === 'enforce';
  const status = stale ? 'Out of date' : result(first);
  const label = status === 'Failed' && change.state === 'merged' && !enforce ? 'Merged with failures' : status;
  if (onOpen) return <section className="grid min-w-0 gap-3 px-2" aria-label="Verdict">
    <div className="flex flex-wrap items-center gap-x-4 gap-y-2 text-xs">
      <span className="inline-flex items-center gap-1.5"><ResultIcon label={status} />Verdict: {label}</span>
      {screenshots > 0 && <span className="inline-flex items-center gap-1.5"><CircleCheck size={14} aria-hidden className="text-success" />Screenshots: {screenshots}</span>}
      <Button size="sm" variant="outline" className="ml-auto max-sm:min-h-11" onClick={onOpen}>View evidence</Button>
    </div>
    <VerdictMode project={project} enforce={enforce} />
  </section>;

  const obligations = checks.filter(c => c.verdictId != null || c.explanation || c.evidence?.length);
  const visible = all ? obligations : obligations.filter(c => c.state !== 'passed').slice(0, 3);
  const checkedAt = first.checkedAt && new Date(first.checkedAt);
  const description = status === 'Out of date'
    ? first.verdictStatus === 'stale_contract' ? 'The contract has changed since this result.'
      : first.previousHead ? `Result is for ${first.previousHead.slice(0, 7)}. Latest is ${change.headSha.slice(0, 7)}.` : 'A newer revision is available.'
    : status === 'No contract' ? 'This change has no contract yet.'
    : status === 'Error' ? 'The Verdict run stopped with an error before a verdict came back.'
    : status === 'Unavailable' ? (first.missingToolchain || first.verdictStatus === 'not_installed' ? 'Verdict isn’t installed on this instance.' : 'The Verdict service is unavailable.')
    : null;
  return <Card size="sm" className="min-w-0 px-3" role="region" aria-label="Verdict contract">
    <div className="flex flex-wrap items-center justify-between gap-2">
      <h3 className="inline-flex items-center gap-2 font-medium">Contract{first.contractHash && <LockKeyhole className="text-muted-foreground" size={12} aria-label="Frozen" />}</h3>
      <span className={`text-xs ${status === 'Failed' ? 'text-destructive' : status === 'Passed' ? 'text-success' : 'text-muted-foreground'}`}>{label}</span>
    </div>
    {description && <p className="text-sm text-muted-foreground">{description}</p>}
    {!!obligations.length && !stale && <>
      <div aria-hidden className="flex flex-wrap gap-1.5">
        {obligations.map((c, i) => <span key={i} className={`size-2 rounded-full ${c.state === 'failed' ? 'bg-destructive' : c.state === 'passed' ? 'bg-success' : 'bg-warning'}`} />)}
      </div>
      <div className="min-w-0">
        {visible.map(c => <Obligation key={`${c.contractHash}:${c.verdictId}:${c.name}`} check={c} />)}
        {(all || visible.length < obligations.length) && <Button variant="ghost" size="sm" className="w-full justify-start border-t px-0 text-muted-foreground max-sm:min-h-11" aria-expanded={all} onClick={() => setAll(!all)}>{all ? 'Show fewer' : `Show all ${obligations.length}`}</Button>}
      </div>
    </>}
    {!stale && !obligations.length && first.output && <Findings check={first} />}
    {!stale && ['Error', 'Unavailable', 'Out of date', 'Not run', 'Insufficient evidence', 'Needs evidence'].includes(status) && <RequestEvidence change={change} />}
    {!stale && checkedAt && Number.isFinite(checkedAt.getTime()) && status !== 'Out of date' && <p className="border-t pt-2 text-xs text-muted-foreground">Checked {change.headSha.slice(0, 7)} at {checkedAt.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit', timeZoneName: 'short' })}</p>}
  </Card>;
}
