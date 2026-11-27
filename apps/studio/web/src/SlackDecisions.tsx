import { useCallback, useEffect, useRef, useState } from 'react';
import { MessageSquare } from 'lucide-react';
import { Button } from './components/ui/button';
import { Input } from './components/ui/input';
import { Badge } from './components/ui/badge';
import { SettingsSection, SettingsStatus } from './components/SettingsSection';
import { DividedList } from './components/DividedList';
import { DetailRow } from './components/DetailRow';
import { EvidenceDialog } from './components/EvidenceDialog';
import { SettingsSkeleton } from './components/SettingsSkeleton';
import { Checkbox } from './components/ui/checkbox';
import { ListToolbar } from './components/ListToolbar';
import { userMessage } from './api-errors.mjs';
import { runAction } from './run-action';
import { botAction, decisionQuery, labelsFor, labelText, percent, precisionLine, type DecisionFilter } from './chat-decisions.mjs';
import { clearChatDecisionLabel, labelChatDecision, loadChatDecisions, type ChatDecision, type ChatDecisionCursor, type ChatDecisionSummary } from './chat';

const NO_FILTER: DecisionFilter = { posted: 'all', outcome: 'all', labelled: 'all', nearThreshold: false, since: '' };
const when = (at: string) => new Date(at).toLocaleString([], { dateStyle: 'medium', timeStyle: 'short' });

/**
 * Settings → Integrations → Slack decisions: an admin reads what the bot decided on quiet messages
 * and labels it, so the team can tune the thresholds. Posted notes are judged helpful or not; silent
 * decisions are judged right or missed. Only an organization admin reaches this page.
 */
export function SlackDecisions({ orgId }: { orgId: string }) {
  const [filter, setFilter] = useState<DecisionFilter>(NO_FILTER);
  const [decisions, setDecisions] = useState<ChatDecision[] | null>(null);
  const [summary, setSummary] = useState<ChatDecisionSummary | null>(null);
  const [next, setNext] = useState<ChatDecisionCursor | null>(null);
  const [loadError, setLoadError] = useState('');
  const [busy, setBusy] = useState('');
  const [notes, setNotes] = useState<Record<string, string>>({});
  const mounted = useRef(true);

  const load = useCallback((signal?: AbortSignal) => loadChatDecisions(orgId, 'slack', decisionQuery(filter), signal)
    .then(page => { if (mounted.current) { setDecisions(page.decisions); setSummary(page.summary); setNext(page.next); setLoadError(''); } })
    .catch(err => { if (mounted.current && !signal?.aborted) setLoadError(userMessage(err)); }), [orgId, filter]);

  useEffect(() => {
    mounted.current = true;
    const controller = new AbortController();
    setDecisions(null);
    void load(controller.signal);
    return () => { mounted.current = false; controller.abort(); };
  }, [load]);

  const more = () => next && runAction(async () => {
    const page = await loadChatDecisions(orgId, 'slack', decisionQuery(filter, next));
    if (!mounted.current) return;
    setDecisions(current => [...(current ?? []), ...page.decisions]); setNext(page.next); setSummary(page.summary);
  }, { toastId: 'slack:decisions:more' });

  /** Choosing the label a decision already has takes it off. */
  const choose = (decision: ChatDecision, label: string) => {
    setBusy(decision.id);
    const work = decision.label?.label === label
      ? () => clearChatDecisionLabel(orgId, 'slack', decision.id)
      : () => labelChatDecision(orgId, 'slack', decision.id, label, notes[decision.id] ?? decision.label?.note ?? '');
    void runAction(async () => {
      await work();
      // The summary changes with each label, so read the page again.
      await load();
    }, { toastId: `slack:decision:${decision.id}` }).finally(() => { if (mounted.current) setBusy(''); });
  };

  const section = (children: React.ReactNode) => <SettingsSection aria-label="Slack decisions">{children}</SettingsSection>;
  if (loadError && !decisions) return section(<SettingsStatus label="Decisions did not load" description={<span role="alert">{loadError}</span>} action={<Button size="sm" variant="outline" onClick={() => void load()}>Try again</Button>} />);
  if (!decisions || !summary) return <SettingsSkeleton label="Loading Slack decisions" rows={2} controls={false} />;

  const filters = <div className="grid gap-2 [&_.list-panel-toolbar]:mb-0">
    <ListToolbar pickers={[
      { ariaLabel: 'Bot action', value: filter.posted, onChange: value => setFilter({ ...filter, posted: value as DecisionFilter['posted'] }), options: [{ value: 'all', label: 'Posted and silent' }, { value: 'posted', label: 'Posted' }, { value: 'silent', label: 'Silent' }] },
      { ariaLabel: 'Outcome', value: filter.outcome, onChange: value => setFilter({ ...filter, outcome: value as DecisionFilter['outcome'] }), options: [{ value: 'all', label: 'Any outcome' }, { value: 'decided', label: 'Decided' }, { value: 'vetoed', label: 'Nothing matched' }, { value: 'failed', label: 'Failed' }] },
      { ariaLabel: 'Label', value: filter.labelled, onChange: value => setFilter({ ...filter, labelled: value as DecisionFilter['labelled'] }), options: [{ value: 'all', label: 'Any label' }, { value: 'unlabelled', label: 'Not labelled' }, { value: 'labelled', label: 'Labelled' }] },
    ]} />
    <div className="flex flex-wrap items-center gap-3">
      <label className="flex items-center gap-2 text-sm"><Checkbox checked={filter.nearThreshold} onCheckedChange={checked => setFilter({ ...filter, nearThreshold: checked })} />Near the threshold</label>
      <label className="flex items-center gap-2 text-sm">Since<Input type="date" className="w-auto" aria-label="Since" value={filter.since} onChange={event => setFilter({ ...filter, since: event.target.value })} /></label>
    </div>
  </div>;

  const labelActions = (decision: ChatDecision) => labelsFor(decision).map(option => <Button key={option.value} size="sm" disabled={busy === decision.id}
    variant={decision.label?.label === option.value ? 'default' : 'outline'} aria-pressed={decision.label?.label === option.value}
    onClick={() => choose(decision, option.value)}>{option.text}</Button>);

  const row = (decision: ChatDecision) => {
    const score = decision.engageP === null ? null : `Score ${decision.engageP.toFixed(2)}${decision.thresholds ? ` of ${decision.thresholds.engage.toFixed(2)} needed` : ''}`;
    return <DetailRow key={decision.id} icon={<MessageSquare size={16} />}
      title={<span className="line-clamp-2 whitespace-pre-line">{decision.excerpt || 'No message text kept'}</span>}
      meta={<>
        <span>{botAction(decision)}</span>
        {score && <span> {score}.</span>}
        {decision.cite && <span> Cited “{decision.cite.title}”.</span>}
        <span className="block text-xs">{when(decision.createdAt)}</span>
      </>}
      actions={<div role="group" aria-label="Label" className="flex flex-wrap justify-end gap-2">
        {labelActions(decision)}
        <EvidenceDialog label="Decision details" triggerLabel="Details">
          <pre className="whitespace-pre-wrap break-words font-sans">{decision.excerpt}</pre>
          {decision.post?.text && <p><b>The note:</b> {decision.post.text}</p>}
          {decision.failure && <p><b>Failure:</b> {decision.failure}</p>}
          {decision.candidates.length > 0 && <div><b>Knowledge it found</b>
            <ul className="mt-1 grid gap-1">{decision.candidates.map(c => <li key={c.id}>{c.title} <Badge>{c.standing}</Badge> <span className="text-muted-foreground">score {c.score.toFixed(1)}</span></li>)}</ul></div>}
          <label className="grid gap-1">Note for the next review
            <Input maxLength={1000} value={notes[decision.id] ?? decision.label?.note ?? ''} onChange={event => setNotes({ ...notes, [decision.id]: event.target.value })} />
            <span className="text-xs text-muted-foreground">Saved with the label you choose.</span>
          </label>
          {decision.label && <p className="text-muted-foreground">{labelText(decision.label.label)}{decision.label.labelledByName ? `, by ${decision.label.labelledByName}` : ''}, {when(decision.label.labelledAt)}.</p>}
          <div role="group" aria-label="Label decision" className="flex flex-wrap gap-2">{labelActions(decision)}</div>
        </EvidenceDialog>
      </div>} />;
  };

  const filtered = filter.posted !== 'all' || filter.outcome !== 'all' || filter.labelled !== 'all' || filter.nearThreshold || !!filter.since;
  const hasHistory = summary.posted + summary.silent > 0;
  return section(<div className="grid gap-3">
    {hasHistory && <p role="status">{precisionLine(summary)}{summary.silentLabelled > 0 && ` Of ${summary.silentLabelled} labelled silent decisions, ${summary.shouldHavePosted} should have posted (${percent(summary.shouldHavePosted / summary.silentLabelled)}).`}</p>}
    {(hasHistory || filtered) && filters}
    {loadError && <p role="alert" className="text-sm text-destructive">{loadError}</p>}
    {decisions.length === 0
      ? <SettingsStatus label={filtered ? 'No decisions match' : 'No Slack decisions yet'} action={filtered && <Button size="sm" variant="secondary" onClick={() => setFilter(NO_FILTER)}>Clear filters</Button>} />
      : <DividedList card>{decisions.map(row)}</DividedList>}
    {next && <div><Button size="sm" variant="outline" onClick={() => void more()}>Show older decisions</Button></div>}
  </div>);
}
