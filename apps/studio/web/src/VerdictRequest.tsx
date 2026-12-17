import { useState } from 'react';
import { ApiError, command } from './api';
import { userMessage } from './api-errors.mjs';
import { Button } from './components/ui/button';
import { Textarea } from './components/ui/textarea';
import type { ReleaseChange } from './release-changes';

export type VerdictRequestKind = 'refresh' | 'request_evidence' | 'revise_contract';

export function canRequest(change: ReleaseChange) {
  return !!change.threadId && !['merged', 'rejected', 'closed'].includes(change.state);
}

/** A deep link can only open this prompt. Only a confirmation sends a request. */
export function VerdictRequest({ change, kind, obligation, close }: {
  change: ReleaseChange; kind: VerdictRequestKind; obligation?: string; close: () => void;
}) {
  const [step, setStep] = useState<'confirm' | 'sending' | 'sent'>('confirm');
  const [revision, setRevision] = useState('');
  const [error, setError] = useState('');
  const revise = kind === 'revise_contract';
  const ready = canRequest(change) && (!revise || revision.trim()) && step === 'confirm';
  async function request() {
    if (!ready || !change.threadId) return;
    setStep('sending');
    setError('');
    const target = `${change.headSha} of ${change.repository}`;
    const text = revise
      ? `Ask Chief to propose a new contract revision for ${target}. Keep the frozen contract intact. Requested change: ${revision.trim()}`
      : `Please run Verdict again on the clean revision ${target} against the current contract and record fresh evidence${obligation ? ' for obligation ' + JSON.stringify(obligation) : ''}. Do not edit, approve or merge the change.`;
    try {
      await command(change.threadId, undefined, 'message', { text });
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
    : <p role="status" className="text-xs text-muted-foreground">{revise ? 'Contract revision requested on the thread.' : 'Fresh evidence requested on the thread.'}</p>;
  return <div className="grid gap-2 text-sm wrap-anywhere">
    {revise ? <label className="grid gap-2">What should Chief change?
      <Textarea value={revision} disabled={step === 'sending'} onChange={event => setRevision(event.target.value)} />
    </label> : <p>Ask the thread to run Verdict again{obligation && ` for ${obligation}`} on {change.headSha.slice(0, 7)}?</p>}
    {error && <p role="alert">{error}</p>}
    <div className="flex flex-wrap gap-2">
      <Button size="sm" disabled={!ready} onClick={() => void request()}>{revise ? 'Request revision' : 'Get fresh evidence'}</Button>
      <Button size="sm" variant="ghost" disabled={step === 'sending'} onClick={close}>Cancel</Button>
    </div>
  </div>;
}
