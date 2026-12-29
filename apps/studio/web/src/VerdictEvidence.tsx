import { checkGuidance, firstCheck } from './verdict-intent.mjs';
import { VerdictBehavior, currentReports } from './VerdictBehavior';
import { useState } from 'react';
import { BookOpen, Circle, CircleAlert, CircleCheck, CircleX, FileText, Gavel, LockKeyhole, MessageCircle, Scale } from 'lucide-react';
import { StatusPill } from './components/StatusPill';
import { HamsterLogo } from './components/HamsterLogo';
import { Card } from './components/ui/card';
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from './components/ui/collapsible';
import { Button } from './components/ui/button';
import { Popover, PopoverContent, PopoverTrigger } from './components/ui/popover';
import { Tooltip, TooltipContent, TooltipTrigger } from './components/ui/tooltip';
import { knowledgeUrl } from './navigation.mjs';
import { dateAndTime } from './reader-dates.mjs';
import type { ReleaseChange, VerdictCheck as Check } from './release-changes';
import { ChangeStatus } from './release-parts';
import { latencyComparison } from './verdict-measurement.mjs';
import { result, verdictDisplay } from './verdict-display';
import { Findings, ModelSummary } from './VerdictFindings';
import { currentModel } from './verdict-model';
import { canRequest, VerdictRequest, type VerdictRequestKind } from './VerdictRequest';

const link = 'cursor-pointer text-foreground underline decoration-border underline-offset-3 hover:decoration-current max-sm:min-h-11';
const variables = (project: string) => `#settings/projects/${encodeURIComponent(project)}/variables`;
const sources = {
  ask: ['Comes from the request', MessageCircle], decision: ['Comes from a decision', Gavel],
  guidance: ['Comes from guidance', FileText], rule: ['Comes from a rule', Scale], knowledge: ['Comes from knowledge', BookOpen],
} as const;

function color(label: string) {
  if (label === 'Passed') return 'text-success';
  if (['Failed', 'Fixing', 'Merged with failures'].includes(label)) return 'text-destructive';
  if (['Not run', 'Running'].includes(label)) return 'text-muted-foreground';
  return 'text-warning';
}

export function VerdictFooter({ change, stale }: { change: ReleaseChange; stale: boolean }) {
  const { footer } = verdictDisplay(change, stale);
  if (footer === 'Passed') return <span className="inline-flex flex-wrap items-center gap-x-2 gap-y-0.5 align-middle @max-2xl/table:justify-end">
    <ChangeStatus change={change} />
    <span className="text-xs text-muted-foreground">{change.checks.every(check => result(check) === 'Passed') ? 'Checks passed' : 'Verdict passed'}</span>
  </span>;
  const tone = ['Running', 'In progress', 'Out of date', 'Not run'].includes(footer) ? 'waiting' : 'attention';
  return <StatusPill tone={tone}>{footer === 'Failed' ? 'Checks failed' : footer}</StatusPill>;
}

function ResultIcon({ label }: { label: string }) {
  const Icon = label === 'Passed' ? CircleCheck : ['Failed', 'Fixing', 'Merged with failures'].includes(label) ? CircleX
    : label === 'Not run' || label === 'Running' ? Circle : CircleAlert;
  return <Icon aria-hidden size={14} className={color(label)} />;
}

/** The way on when this change's check can never run again and the project requires checks. */
function NextStep({ project, text, note }: { project: string; text: string; note?: string }) {
  return <div className="grid max-w-prose gap-1">
    <p className="text-sm text-foreground">{text}</p>
    {note && <p className="text-xs text-muted-foreground">{note} <a className={`${link} whitespace-nowrap`} href={variables(project)}>Open project variables</a></p>}
  </div>;
}

function VerdictMode({ project, enforce }: { project: string; enforce: boolean }) {
  return <p className="flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-muted-foreground">
    {enforce ? 'The contract must pass before this change can merge.' : 'Verdict checks do not block a merge.'}
    <a className={link} href={variables(project)}>Open project variables</a>
  </p>;
}

function Dots({ checks }: { checks: Check[] }) {
  const labels = checks.map(result);
  const summary = [...new Set(labels)].map(label => `${labels.filter(s => s === label).length} ${label.toLowerCase()}`).join(', ');
  return <Tooltip><TooltipTrigger aria-label={summary} className="flex min-h-8 flex-wrap items-center gap-1.5">
    {labels.map((label, i) => <span key={i} className={`size-2 rounded-full ${color(label)} ${label === 'Not run' ? 'border border-current' : label === 'Running' ? 'bg-info motion-safe:animate-pulse' : 'bg-current'}`} />)}
  </TooltipTrigger><TooltipContent>{summary}</TooltipContent></Tooltip>;
}

function measured(check: Check) {
  const obs = (check.evidence?.find(item => item.observation.result === 'fail') ?? check.evidence?.[0])?.observation;
  if (obs?.measurement) return latencyComparison(obs.measurement) ?? 'Measurement unavailable.';
  if (obs?.note) return obs.note;
  if (obs?.exit_code != null) return `Exit ${obs.exit_code}`;
  if (result(check) === 'Running') return 'Checking now';
  if (result(check) === 'Not run') return check.explanation;
  return !check.evidence?.length && !check.output ? 'No evidence yet' : null;
}

function Obligation({ check, model, project, focus, suffix, ask }: {
  model: ReturnType<typeof currentModel>;
  check: Check; project: string; focus: boolean; suffix: string; ask?: () => void;
}) {
  const [details, setDetails] = useState(focus);
  const label = result(check);
  const value = model ? <ModelSummary {...model} /> : measured(check);
  const source = check.source;
  const [from, Icon] = sources[source?.kind ?? 'knowledge'] ?? sources.knowledge;
  const title = source && `${from}: ${source.title || source.id}`;
  return <Collapsible defaultOpen={focus || !!model?.proof.counterexample} className="min-w-0 border-t">
    <CollapsibleTrigger className="flex min-h-11 w-full cursor-pointer items-center gap-2 py-2 text-left sm:min-h-9">
      <span className={`inline-flex items-center gap-1.5 text-xs ${label==='Passed'?'text-muted-foreground':color(label)}`}><ResultIcon label={label} />{label}{check.mandatory === false ? ' · Optional' : ''}</span>
      <span className="min-w-0 flex-1 text-sm wrap-anywhere">{check.displayName || check.name}</span>
      {['Fixing', 'Running'].includes(label) && <HamsterLogo size={11} className="shrink-0 text-muted-foreground motion-safe:animate-spin" />}
    </CollapsibleTrigger>
    {source?.kind==='decision' && !details && <a className="mb-2 inline-flex max-w-full items-center gap-1 text-xs underline decoration-border underline-offset-2" title={title}
      href={knowledgeUrl({project,doc:source.id,version:source.revision})}><Gavel size={13} className="shrink-0" aria-hidden />
      <span className="truncate">{title}</span>{source.revision && <span className="shrink-0">· {source.revision.slice(0,7)}</span>}
    </a>}
    <CollapsibleContent className="mb-2.5 ml-1.5 grid min-w-0 gap-1 border-l pl-3 text-xs text-muted-foreground wrap-anywhere">
      {!details && value && <p>{value}</p>}
      {!details && check.limitations && <p><strong>Limits</strong> · {check.limitations}</p>}
      <div className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1">
        {source && (source.kind!=='decision'||details) && <a href={knowledgeUrl({ project, doc: source.id, version: source.revision })} title={title}
          className="inline-flex min-w-0 flex-1 items-center gap-1 underline decoration-border underline-offset-3 hover:decoration-current max-sm:min-h-11">
          <Icon size={12} className="shrink-0" aria-hidden /><span className="truncate">{title}</span>
        </a>}
        <button type="button" className={link} aria-expanded={details} onClick={() => setDetails(!details)}>{details ? 'Close evidence' : 'Open evidence'}</button>
        {ask && label === 'Passed' && <button type="button" className={link} onClick={ask}>Request evidence</button>}
      </div>
      {details && <Findings check={check} model={model} suffix={suffix} heading={check.displayName || check.name} />}
    </CollapsibleContent>
  </Collapsible>;
}

export function VerdictEvidence({ change, project, onOpen, screenshots, stale, baseChanged = false, children, deepLink = false }: {
  change: ReleaseChange; project: string; onOpen?: () => void; screenshots: number; stale: boolean; baseChanged?: boolean; children?: React.ReactNode; deepLink?: boolean;
}) {
  const query = new URLSearchParams(deepLink ? window.location.search : '');
  const focus = query.get('obligation');
  const { first, label, obligations, enforce, blocked, fixes, history } = verdictDisplay(change, stale);
  const selected = obligations.find(c => c.requirementId === focus);
  const [all, setAll] = useState(!!selected);
  const [showLock, setShowLock] = useState(false);
  const locked = obligations.filter(c => c.contractHash || c.verdictFreeze);
  const chief = locked.length > 0 && locked.every(c => c.verdictFreeze && c.verdictSource === 'chief_request');
  const editable = !stale && canRequest(change);
  const retry = canRequest(change) && !!change.verdict?.actions?.includes('try_again');
  const revise = editable && !!locked.length && !retry && label !== 'Running';
  const [prompt, setRequest] = useState<{ kind: VerdictRequestKind; obligation?: string; requirementId?: string } | null>(() => {
    const action = query.get('action');
    if (action === 'refresh' && retry) return { kind: 'refresh' };
    if (action === 'revise_contract' && revise) return { kind: 'revise_contract' };
    if (action === 'request_evidence' && editable && selected && result(selected) === 'Passed') return { kind: 'request_evidence', obligation: selected.name, requirementId: selected.requirementId };
    return null;
  });
  if (!first) return children ?? null;
  // A base-only update invalidates comparisons but keeps checks on this head.
  const showBehavior = !baseChanged && !stale && !history && ['Passed','Failed','Merged with failures','Insufficient evidence','Needs evidence'].includes(label);
  const reports = showBehavior ? currentReports(change) : [];
  const propose = showBehavior && revise && change.verdict?.actions?.includes('revise_contract');
  const guidance = !stale && !history && !prompt && (label !== 'Passed' || (!baseChanged && obligations.every(c=>result(c)==='Passed')))
    ? checkGuidance(change,retry) : '';
  const step = stale ? undefined : change.verdict?.next_step;
  const mode = step ? <NextStep project={project} text={step} note={change.verdict?.settings_note} /> : <VerdictMode project={project} enforce={enforce || blocked} />;
  if (onOpen) return <section className="grid min-w-0 gap-3 px-2" aria-label="Verdict">
    <div className="flex flex-wrap items-center gap-x-4 gap-y-2 text-xs">
      <span className="inline-flex items-center gap-1.5"><ResultIcon label={label} />Verdict: {label}</span>
      {guidance && <span>{guidance}</span>}
      {screenshots > 0 && <span className="inline-flex items-center gap-1.5"><CircleCheck size={14} aria-hidden className="text-success" />Screenshots: {screenshots}</span>}
      <Button size="sm" variant="outline" className="ml-auto max-sm:min-h-11" onClick={onOpen}>View evidence</Button>
    </div>
    {showBehavior && <VerdictBehavior change={change} project={project} compact />}
    {mode}
  </section>;
  const attention = obligations.filter(c => result(c) !== 'Passed');
  const preview = attention.length || history ? attention : obligations.filter(c => c.limitations);
  const priority: Check | undefined = !history && !attention.length && label === 'Passed' ? firstCheck(obligations,reports) : undefined;
  const showBoth = label === 'Failed' && obligations.length <= 2 && !history;
  const visible = all || showBoth ? obligations : priority ? [priority] : preview.slice(0,3);
  const hiddenLimits = obligations.filter(c=>c.limitations && !visible.includes(c)).length;
  const failures = obligations.filter(c => result(c) === 'Failed').length;
  const countLabel = label === 'Failed' && !fixes && failures > 0 ? `${failures} of ${obligations.length} failed`
    : label !== 'Passed' || !obligations.length ? label
    : !attention.length ? `${obligations.length} of ${obligations.length} passed`
    : attention.every(c=>c.mandatory===false) ? 'Required checks passed' : label;
  const checkedAt = first.checkedAt && new Date(first.checkedAt);
  const description = label === 'Out of date'
    ? first.verdictStatus === 'stale_contract' ? 'The contract has changed since this result.'
      : first.previousHead ? `Result is for ${first.previousHead.slice(0, 7)}. Latest is ${change.headSha.slice(0, 7)}.` : 'A newer revision is available.'
    : label === 'No contract' ? 'This change has no contract yet.'
    : label === 'Error' ? change.verdict?.summary || 'The Verdict run stopped with an error before a verdict came back.'
    : label === 'Unavailable' && first.refreshFailure ? first.refreshFailure
    : label === 'Unavailable' ? (first.missingToolchain || first.verdictStatus === 'not_installed' ? "Verdict isn't installed on this instance." : 'The Verdict service is unavailable.')
    : null;
  const showTime = checkedAt && Number.isFinite(checkedAt.getTime()) && !description;
  const lockText = chief ? "Chief wrote this contract. The thread can't change it." : 'This contract is frozen.';
  const checks = <Card size="sm" className="min-w-0 px-3" role="region" aria-label="Verdict contract">
    <div className="flex flex-wrap items-center gap-2">
      <h3 className="inline-flex items-center gap-2 font-medium">Checks on this change</h3>
      {!!locked.length && <Popover open={showLock} onOpenChange={setShowLock}>
        <PopoverTrigger aria-label="Frozen contract" title={lockText} openOnHover className="inline-flex size-8 cursor-pointer items-center justify-center text-muted-foreground max-sm:size-11"><LockKeyhole size={14} /></PopoverTrigger>
        <PopoverContent className="grid gap-2 text-xs">
          <p>{lockText}</p>
          {revise && !prompt && <button className={`${link} w-fit`} type="button" onClick={() => { setShowLock(false); setRequest({ kind: 'revise_contract' }); }}>Revise contract</button>}
        </PopoverContent>
      </Popover>}
      <div className="ml-auto flex items-center gap-2.5 text-xs">
        {retry && !prompt && <button type="button" title="Chief checks the change through Verdict again." className={link} onClick={() => setRequest({ kind: 'refresh' })}>Try again</button>}
        <span className={label === 'Passed' ? 'font-medium text-foreground' : color(label)}>{countLabel}</span>
      </div>
    </div>
    {prompt && (prompt.kind === 'refresh' ? retry : editable) && <VerdictRequest key={JSON.stringify([change.id,change.headSha,prompt.kind])} project={project} change={change} {...prompt} close={() => setRequest(null)} />}
    {description && <p className="text-xs text-muted-foreground">{description}</p>}
    {guidance && label!=='Passed' && <p className="text-sm">{guidance}</p>}
    {history && first.previousDecision && <p className="text-xs text-muted-foreground">Previous result: {first.previousDecision}.</p>}
    {!!obligations.length && <>
      {!reports.length && !history && obligations.length>3 && <Dots checks={obligations} />}
      <div className="min-w-0">
        {visible.map((c, i) => history ? <div key={i} className="flex min-h-9 items-center gap-2 border-t py-2 opacity-60">
          <span className={`inline-flex items-center gap-1.5 text-xs ${color(result(c))}`}><ResultIcon label={result(c)} />{result(c)}</span>
          <span className="min-w-0 flex-1 text-sm wrap-anywhere">{c.displayName || c.name}</span>
        </div> : <Obligation key={c.requirementId ?? `${c.contractHash}:${c.verdictId}:${c.name}`} check={c} project={project}
          model={stale ? undefined : currentModel(change, c)}
          focus={c === selected} suffix={visible.slice(0, i).some(prev => prev.verdictId === c.verdictId && !!prev.verdictFreeze === !!c.verdictFreeze) ? '-' + i : ''}
          ask={editable && !prompt && !retry ? () => setRequest({ kind: 'request_evidence', obligation: c.name, requirementId: c.requirementId }) : undefined} />)}
        {(!showBoth && (all || visible.length < obligations.length)) && <button type="button" className="min-h-11 w-full cursor-pointer border-t text-left text-xs text-muted-foreground hover:text-foreground sm:min-h-9" aria-expanded={all} onClick={() => setAll(!all)}>{all ? 'Show less' : `Show all ${obligations.length}`}{!all && !!hiddenLimits && priority && <span> · {hiddenLimits} with limits</span>}</button>}
        {(showTime || (guidance && label === 'Passed')) &&
          <div className="flex flex-wrap items-baseline justify-between gap-x-3 gap-y-1 border-t pt-2.5 text-xs text-muted-foreground">
            {showTime &&
              <p>{label === 'Running' ? 'Checking' : 'Checked'} {change.headSha.slice(0, 7)} on {dateAndTime(checkedAt, undefined, undefined, { timeZoneName: 'short' })}</p>}
            {guidance && label === 'Passed' && <span className="font-medium text-foreground">{guidance}</span>}
          </div>}
      </div>
    </>}
    {!stale && !obligations.length && first.output && <details className="min-w-0 text-xs"><summary className="cursor-pointer">Open evidence</summary><Findings check={first} suffix="" /></details>}
  </Card>;
  return <>
    <div className="grid min-w-0 gap-4 p-0.5">
      {children}
      {checks}
    </div>
    {reports.length>0 && <VerdictBehavior change={change} project={project} editable={!!propose && !prompt} />}
    {mode}
  </>;
}
