import { useState } from 'react';
import { apiSession, canOpenProjectSource, request } from './api';
import { SettingsRow, SettingsSection } from './components/SettingsSection';
import { DividedList } from './components/DividedList';
import { LoadingPulse } from './components/LoadingPulse';
import { Button } from './components/ui/button';
import { useMountEffect } from './hooks/useMountEffect';
import { userMessage } from './api-errors.mjs';
import { runAction } from './run-action';

/** Why a hand-off that is on cannot run: its member lost the access it needs, its connection ended, its saved event is missing, or its read from Signals failed. */
type Stopped = 'access' | 'connection' | 'signals' | 'cursor' | null;

/** `GET …/telemetry/handoff`: off, set by the operator, or turned on by a member and run as them. */
export type Handoff = { on: false; canManage: boolean }
  | { on: true; operator: true; canManage: false; active: boolean; stopped: Stopped }
  | { on: true; operator: false; canManage: boolean; active: boolean; stopped: Stopped; startWork: boolean; canStartWork: boolean;
      repository: boolean; turnedOnBy: { id: string; name: string; at: string } };

/** The incident hand-off of one project, in Settings > Telemetry. Mounted once per project (`key`). */
export function SignalsHandoff({ orgId, projectId }: { orgId: string; projectId: string }) {
  const path = `/api/v1/organizations/${encodeURIComponent(orgId)}/projects/${encodeURIComponent(projectId)}/telemetry/handoff`;
  const [handoff, setHandoff] = useState<Handoff | null>(null);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  useMountEffect(() => {
    const abort = new AbortController();
    request<Handoff>(path, { signal: abort.signal })
      .then(loaded => { if (!abort.signal.aborted) setHandoff(loaded); })
      .catch(failure => { if (!abort.signal.aborted) setError(userMessage(failure)); });
    return () => abort.abort();
  });
  async function act(method: 'PUT' | 'DELETE', toastId: string, target = path, body?: object) {
    if (busy) return;
    setBusy(true); setError('');
    try {
      await runAction(async () => {
        setHandoff(await request<Handoff>(target, body ? { method, body: JSON.stringify(body) } : { method }));
      }, { toastId, onFormError: setError });
    } finally { setBusy(false); }
  }
  const member = handoff?.on && !handoff.operator ? handoff : null;
  const you = !!member && member.turnedOnBy.id === apiSession()?.user.id;
  const actor = you ? 'you' : member?.turnedOnBy.name;
  const their = you ? 'your' : 'their';
  const source = canOpenProjectSource(apiSession(), projectId)
    ? <a className="underline underline-offset-4" href={`#settings/projects/${encodeURIComponent(projectId)}/source`}>Source</a> : 'Source';
  const noRepository = <>Work won’t start until a repository is selected in {source}.</>;
  const state = !handoff ? '' : !handoff.on ? (handoff.canManage
    ? 'Runs with your project access.'
    : 'Off. Ask a member who manages this project’s access to turn this on.')
    : handoff.stopped === 'cursor' ? (handoff.operator || !handoff.canManage
      ? 'Stopped: Signals no longer has the event where the hand-off stopped.'
      : 'Stopped: Signals no longer has the saved event; turn the hand-off off and back on to start from the latest event.')
    : handoff.stopped === 'signals' ? 'Stopped: Signals cannot be read for this project.'
    : handoff.operator ? (handoff.active ? 'Running, managed by this installation.'
      : 'Stopped: this installation’s agent connection expired or no longer reaches this project. Ask your instance operator.')
    : handoff.active ? `Running as ${actor}.`
    : handoff.stopped === 'access' ? `Stopped: ${you ? 'you no longer have' : `${handoff.turnedOnBy.name} no longer has`} the access the hand-off needs in this project.`
    : `Stopped: ${you ? 'your' : `${handoff.turnedOnBy.name}’s`} Incident hand-off connection was revoked or has ended.`;
  // A manager runs it as themselves: turning it on, again once it stopped, or in place of another member.
  const turnOn = !member ? 'Turn on' : member.active ? (you ? null : 'Run as you') : (member.stopped === 'signals' || member.stopped === 'cursor') ? null : 'Turn on';
  return <SettingsSection label="Incident hand-off" aria-busy={busy || (!handoff && !error)}>
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    {!handoff && !error && <LoadingPulse label="Loading…" />}
    {handoff && <DividedList card>
      <SettingsRow label="Analyze new incidents" description={<>
        <p className="m-0">When Signals opens an incident, Chief records its analysis on the issue’s thread.</p>
        <p className="m-0">{state}</p>
      </>}
        control={handoff.canManage && <>
          {turnOn && <Button type="button" size="sm" variant={member ? 'ghost' : 'outline'} disabled={busy}
            onClick={() => void act('PUT', 'telemetry:handoff-on')}>{turnOn}</Button>}
          {member && <Button type="button" size="sm" variant="outline" disabled={busy} aria-label="Turn incident hand-off off"
            onClick={() => void act('DELETE', 'telemetry:handoff-off')}>Turn off</Button>}
        </>} />
      {member && <SettingsRow label="Start work" description={<>
        {member.startWork
          ? (member.repository ? `When Chief recommends work and the issue’s thread has none, a delivery sandbox starts work there as ${actor}. It uses ${their} edit and approve permission. A person still approves and merges the change.` : noRepository)
          : member.canStartWork ? 'Starts a delivery sandbox when Chief recommends work and the issue’s thread has none.'
          : 'Off. Chief analyzes incidents without starting work.'}
        {!member.canStartWork && (you
          ? ' You need permission to manage this project’s access to change this setting.'
          : ` Only ${member.turnedOnBy.name} can change this setting.`)}
        {!member.startWork && !member.repository && <p className="m-0">{noRepository}</p>}
      </>}
        control={member.canStartWork && <Button type="button" size="sm" variant="outline" disabled={busy || (!member.startWork && !member.repository)} aria-pressed={member.startWork}
          aria-label={member.startWork ? 'Turn Start work off' : 'Turn Start work on'}
          onClick={() => void act('PUT', 'telemetry:handoff-start-work', `${path}/start-work`, { on: !member.startWork })}>
          {member.startWork ? 'Turn off' : 'Turn on'}</Button>} />}
    </DividedList>}
  </SettingsSection>;
}
