import { useState } from 'react';
import { request } from './api';
import { loadAgentConnections, type AgentConnection } from './agent-connections';
import { SettingsRow, SettingsSection } from './components/SettingsSection';
import { DividedList } from './components/DividedList';
import { LoadingPulse } from './components/LoadingPulse';
import { Button } from './components/ui/button';
import { PillPicker } from './components/PillPicker';
import { useMountEffect } from './hooks/useMountEffect';
import { userMessage } from './api-errors.mjs';
import { runAction } from './run-action';

/** Why a hand-off that is on cannot run: its agent connection, or its read from Signals. */
type Stopped = 'connection' | 'signals' | null;

/** `GET …/telemetry/handoff`: off, set by the operator, or turned on by a member with their own agent connection. */
export type Handoff = { on: false; canManage: boolean }
  | { on: true; operator: true; canManage: false; active: boolean; stopped: Stopped }
  | { on: true; operator: false; canManage: boolean; active: boolean; stopped: Stopped; startWork: boolean; canStartWork: boolean;
      turnedOnBy: { id: string; name: string; at: string };
      connection: { id: string; label: string; expiresAt: string } };

/** The member's own live connections that reach `projectId`. */
function reaching(connections: AgentConnection[], projectId: string) {
  return connections.filter(connection => (connection.status === 'connected' || connection.status === 'pending')
    && (connection.projectId === projectId || connection.alsoProjects.some(project => project.id === projectId)));
}

const date = (value: string) => new Date(value).toLocaleDateString(undefined, { dateStyle: 'long' });

/** The incident hand-off of one project, in Settings > Telemetry. Mounted once per project (`key`). */
export function SignalsHandoff({ orgId, projectId }: { orgId: string; projectId: string }) {
  const path = `/api/v1/organizations/${encodeURIComponent(orgId)}/projects/${encodeURIComponent(projectId)}/telemetry/handoff`;
  const [handoff, setHandoff] = useState<Handoff | null>(null);
  const [connections, setConnections] = useState<AgentConnection[] | null>(null);
  const [connectionId, setConnectionId] = useState('');
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const [choosing, setChoosing] = useState(false);
  useMountEffect(() => {
    const abort = new AbortController();
    void (async () => {
      const loaded = await request<Handoff>(path, { signal: abort.signal });
      if (abort.signal.aborted) return;
      setHandoff(loaded);
      if (!loaded.canManage) return;
      const data = await loadAgentConnections(abort.signal);
      if (!abort.signal.aborted) setConnections(reaching(data.connections, projectId));
    })().catch(failure => { if (!abort.signal.aborted) setError(userMessage(failure)); });
    return () => abort.abort();
  });
  async function act(method: 'PUT' | 'DELETE', toastId: string, target = path, body?: object) {
    if (busy) return;
    setBusy(true); setError('');
    try {
      await runAction(async () => {
        setHandoff(await request<Handoff>(target, method === 'PUT' ? { method, body: JSON.stringify(body ?? { connectionId }) } : { method }));
        setChoosing(false);
      }, { toastId, onFormError: setError });
    } finally { setBusy(false); }
  }
  const member = handoff?.on && !handoff.operator ? handoff : null;
  const connectionName = member && `${member.connection.label.replace(/\s+connection$/i, '')} connection`;
  const state = !handoff ? '' : !handoff.on ? 'New incidents are not analyzed. They wait on the Signals page until a member starts work.'
    : handoff.stopped === 'signals' ? 'Stopped: Signals cannot be read for this project, so its new incidents are not analyzed.'
    : handoff.operator ? (handoff.active ? 'New incidents are analyzed and recorded on their issues’ threads. Managed by this installation.'
      : 'Stopped: the agent connection this installation manages expired or no longer reaches this project. Ask your instance operator.')
    : handoff.active ? `New incidents are analyzed and recorded on their issues’ threads, as ${handoff.turnedOnBy.name}. This stops when their ${connectionName} expires on ${date(handoff.connection.expiresAt)}.`
    : `Stopped: ${handoff.turnedOnBy.name}’s ${connectionName} expired or no longer reaches this project. Choose another agent connection to turn it on again.`;
  return <SettingsSection label="Incident hand-off" aria-busy={busy || (!handoff && !error)}
    description="Chief analyzes each new incident of this project and records it on its issue’s thread, as the member who turns this on. It starts work only with Start work on.">
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    {!handoff && !error && <LoadingPulse label="Loading…" />}
    {handoff && <DividedList card>
      <SettingsRow label="Hand-off" description={state}
        control={handoff.canManage && <>
          <Button type="button" size="sm" variant={member ? 'ghost' : 'outline'} disabled={busy} aria-expanded={choosing} onClick={() => setChoosing(!choosing)}>
            {choosing ? 'Cancel' : member ? 'Change connection' : 'Turn on'}</Button>
          {member && <Button type="button" size="sm" variant="outline" disabled={busy} aria-label="Turn incident hand-off off"
            onClick={() => void act('DELETE', 'telemetry:handoff-off')}>Turn off</Button>}
        </>}>
        {handoff.canManage && choosing && <form className="flex flex-wrap items-center justify-end gap-2"
          onSubmit={event => { event.preventDefault(); void act('PUT', 'telemetry:handoff-on'); }}>
          <div className="w-72 max-w-full"><PillPicker variant="field" ariaLabel="Agent connection" value={connectionId} onChange={setConnectionId} disabled={busy || !connections}
            options={[{ value: '', label: connections && !connections.length ? 'None of your agent connections reaches this project' : 'Choose agent connection' },
              ...(connections ?? []).map(connection => ({ value: connection.id, label: connection.label }))]} /></div>
          <Button type="submit" size="sm" disabled={busy || !connectionId}>{member ? 'Use this connection' : 'Turn on'}</Button>
        </form>}
      </SettingsRow>
      {member && <SettingsRow label="Start work" description={member.startWork
        ? `When Chief recommends work for an incident and its issue’s thread has no work yet, work starts on that thread as ${member.turnedOnBy.name}, with their edit and approve permission. A person still approves and merges its change.`
        : 'Incidents are recorded on their threads and wait for a member to start work.'}
        control={member.canStartWork && <Button type="button" size="sm" variant="outline" disabled={busy} aria-pressed={member.startWork}
          aria-label={member.startWork ? 'Turn Start work off' : 'Turn Start work on'}
          onClick={() => void act('PUT', 'telemetry:handoff-start-work', `${path}/start-work`, { on: !member.startWork })}>
          {member.startWork ? 'Turn off' : 'Turn on'}</Button>} />}
    </DividedList>}
  </SettingsSection>;
}
