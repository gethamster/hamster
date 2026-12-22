import { useEffect, useRef, useSyncExternalStore } from 'react';
import { apiSession, ApiError, command } from './api';
import { userMessage } from './api-errors.mjs';
import { Button } from './components/ui/button';
import { Checkbox } from './components/ui/checkbox';
import { NativeSelect } from './components/ui/native-select';
import { Textarea } from './components/ui/textarea';
import { VerdictDecisionPicker, type DecisionPin } from './VerdictDecisionPicker';
import { useDecisionReview, VerdictDecisionReview, type VerifiedDecision } from './VerdictDecisionReview';
import type { ReleaseChange } from './release-changes';
import { handoff, wording } from './verdict-intent.mjs';

type Scope = 'change' | 'team' | 'decision';
type Draft = {
  indices: number[]; from?: 'before' | 'after'; text: string; scope: Scope; future: boolean; pin?: DecisionPin;
  sending?: boolean; error?: string; sent?: boolean;
};

// Keep edits in this signed-in view only. Neither navigation nor reopening a
// change may deliver a message or transfer an answer to different evidence.
function createDrafts() {
  const entries = new Map<string,Draft>();
  const listeners = new Set<() => void>();
  return {
    entries,
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => {listeners.delete(listener);};
    },
    set(key: string, draft?: Draft) {
      if (draft) entries.set(key,draft);
      else entries.delete(key);
      for (const listener of listeners) listener();
    }
  };
}

const sessions = new WeakMap<object, ReturnType<typeof createDrafts>>();
function sessionDrafts() {
  const session = apiSession();
  if (!session) return createDrafts();
  if (!sessions.has(session)) sessions.set(session,createDrafts());
  return sessions.get(session)!;
}

export function useIntent(project: string, change: ReleaseChange, reportIndex: number, first: number) {
  const store = sessionDrafts();
  const base = JSON.stringify([project,change.threadId,change.id,change.repository,reportIndex,first]);
  const key = base+JSON.stringify([change.baseSha,change.headSha,change.verdict?.behavior?.[reportIndex],
    change.checks.filter(c=>c.reportOnly).map(c=>[c.contractHash,c.verdictRevision,c.verdictFreeze,c.requirementId,c.source])]);
  const draft = useSyncExternalStore(store.subscribe,()=>store.entries.get(key));
  const older = !draft && [...store.entries].some(([k,v])=>k.startsWith(base) && !v.sent);
  function update(next?: Draft) { store.set(key,next); }
  async function send(verified?: VerifiedDecision) {
    if (!draft || store.entries.get(key) !== draft || sessionDrafts() !== store || draft.sending || draft.sent || !draft.text.trim()
      || (draft.scope === 'decision' && (!verified || verified.pin !== draft.pin)) || !change.threadId) return;
    const sending = {...draft, sending:true, error:undefined};
    update(sending);
    if (verified && (!await verified.confirm() || sessionDrafts() !== store || store.entries.get(key) !== sending)) {
      if (store.entries.get(key) === sending) update({...draft,error:undefined});
      return;
    }
    try {
      const text = handoff(change,reportIndex,draft.indices,{...draft,decisionReview:verified?.review});
      await command(change.threadId, undefined, 'message', {text});
      update({...draft,sent:true,error:undefined});
    } catch (err) {
      if (err instanceof ApiError && err.stored) update({...draft,sent:true,error:err.message});
      else update({...draft,error:userMessage(err)});
    }
  }
  return {draft,older,update,send};
}

export function IntentEditor({ project, draft, update, send, change, reportIndex, cancel, fresh }: {
  project: string; draft: Draft; update: (draft?: Draft)=>void; send: (verified?: VerifiedDecision)=>Promise<void>; change: ReleaseChange;
  reportIndex: number; cancel: ()=>void; fresh: boolean;
}) {
  const input = useRef<HTMLTextAreaElement>(null);
  const receipt = useRef<HTMLParagraphElement>(null);
  const rows = draft.indices.map(i=>change.verdict!.behavior![reportIndex].differences[i]);
  const pin = !draft.sent && draft.scope === 'decision' ? draft.pin : undefined;
  const decision = useDecisionReview(project, pin, change.checks, rows[0], draft.from);
  const {describeInput,empty,key} = wording(rows);
  useEffect(() => {
    if (fresh) (draft.sent ? receipt : input).current?.focus();
  },[fresh,draft.sent,draft.error]);
  const patch = (changes: Partial<Draft>) => update({...draft,error:undefined,...changes});
  if (draft.sent) return <div className="flex flex-wrap items-center gap-2 text-sm">
    <p tabIndex={-1} ref={receipt} role={draft.error?'alert':'status'}>{draft.error || 'Sent to Chief for review.'}</p>
    <Button type="button" size="sm" variant="ghost" onClick={cancel}>Done</Button>
  </div>;
  return <fieldset disabled={draft.sending} className="grid min-w-0 gap-3 border-t pt-3 text-sm">
    <label className="grid min-w-0 gap-1.5 font-medium">What should happen?
      <Textarea className="font-normal" ref={input} value={draft.text} placeholder="Describe the expected result"
        onChange={event=>patch({text:event.target.value,from:undefined})} />
    </label>
    <p className="max-h-24 overflow-auto text-xs text-muted-foreground wrap-anywhere">
      <bdi>{rows.length>1 ? rows.length+' examples' : empty && key ? 'Empty '+key.toLowerCase() : describeInput(rows[0])}</bdi> · {change.baseSha!.slice(0,7)} → {change.headSha.slice(0,7)}
    </p>
    <label className="flex flex-wrap items-center gap-2">Team decision
      <NativeSelect value={draft.scope} onChange={e=>patch({scope:e.target.value as Scope,pin:undefined})}>
        <option value="change">None</option>
        <option value="decision">Use an accepted decision</option>
        <option value="team">Propose a new decision</option>
      </NativeSelect>
    </label>
    {draft.scope==='decision' && <VerdictDecisionPicker project={project} value={draft.pin} onChange={pin=>patch({pin})} />}
    {pin && <VerdictDecisionReview {...decision} />}
    {draft.scope==='team' && <p className="text-xs text-muted-foreground">Ask the team to approve the decision before adding a requirement.</p>}
    <label className="flex min-h-9 items-center gap-2">
      <Checkbox checked={draft.future} onCheckedChange={future=>patch({future})} />
      Check this on future changes
    </label>
    {draft.future && <p className="text-xs text-muted-foreground">Ask Chief to propose a standing requirement and verify it on each applicable revision.</p>}
    {draft.error && <p role="alert">{draft.error}</p>}
    <div className="flex flex-wrap items-center gap-1.5">
      <Button type="button" size="sm" className="max-sm:min-h-11" disabled={draft.sending || !draft.text.trim() || (draft.scope==='decision' && !decision.verified)}
        onClick={()=>void send(decision.verified)}>{draft.sending?'Sending…':'Send to Chief'}</Button>
      <Button type="button" size="sm" className="max-sm:min-h-11" variant="ghost" disabled={draft.sending} onClick={cancel}>Discard draft</Button>
    </div>
  </fieldset>;
}
