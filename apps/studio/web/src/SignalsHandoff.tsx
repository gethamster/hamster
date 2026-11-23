import { useState } from 'react';
import { request } from './api';
import { loadAgentConnections, type AgentConnection } from './agent-connections';
import { SettingsRow, SettingsSection } from './components/SettingsSection';
import { DividedList } from './components/DividedList';
import { LoadingPulse } from './components/LoadingPulse';
import { Button } from './components/ui/button';
import { Choice, formClass } from './admin/AdminControls';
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
      await runAction(async () => setHandoff(await request<Handoff>(target, method === 'PUT'
        ? { method, body: JSON.stringify(body ?? { connectionId }) } : { method })), { toastId, onFormError: setError });
    } finally { setBusy(false); }
  }
  const member = handoff?.on && !handoff.operator ? handoff : null;
  return <SettingsSection label="Incident hand-off" aria-busy={busy || (!handoff && !error)}
    description="Chief analyses each new incident of this project and records it on its issue's thread, in the name of the member who turns this on. It starts work only with Start work on.">
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    {!handoff && !error && <LoadingPulse label="Loading…" />}
    {handoff && <DividedList card>
      <SettingsRow label="State" description={!handoff.on ? 'Off. Incidents wait on the Signals page until a member starts work.'
        : handoff.stopped === 'signals' ? 'Stopped: Signals is not answering for this project, so new incidents are not read. It starts again on its own once Signals answers.'
        : handoff.operator ? (handoff.active ? "On. This installation's operator set it, so it cannot be changed here."
          : "Stopped: the agent connection this installation's operator set has ended or no longer reaches this project. Only the operator can set another.")
        : handoff.active ? 'On.' : 'Stopped: its agent connection has ended or no longer reaches this project. Choose another to turn it on again.'} />
      {member && <SettingsRow label="Turned on by" description={`${member.turnedOnBy.name}, with the agent connection ${member.connection.label}. That connection ends on ${date(member.connection.expiresAt)}; reconnect it in Settings > Agents to keep the hand-off.`} />}
      {member && <SettingsRow label="Start work" description={member.startWork
        ? `On. When Chief recommends work for an incident and its issue's thread has no work yet, work starts on that thread in ${member.turnedOnBy.name}'s name, under their edit and approve. A person still approves and merges its change.`
        : 'Off. Incidents are recorded on their threads and wait for a member to start work.'}
        control={member.canStartWork && <Button type="button" size="sm" variant="outline" disabled={busy} aria-pressed={member.startWork}
          aria-label={member.startWork ? 'Turn Start work off' : 'Turn Start work on'}
          onClick={() => void act('PUT', 'telemetry:handoff-start-work', `${path}/start-work`, { on: !member.startWork })}>
          {member.startWork ? 'Turn off' : 'Turn on'}</Button>} />}
    </DividedList>}
    {handoff?.canManage && <form className={formClass} onSubmit={event => { event.preventDefault(); void act('PUT', 'telemetry:handoff-on'); }}>
      <Choice label="Agent connection" value={connectionId} onValueChange={setConnectionId} disabled={busy || !connections}
        empty={connections && !connections.length ? 'None of your agent connections reaches this project' : undefined}
        items={(connections ?? []).map(connection => ({ id: connection.id, name: connection.label }))} />
      <div className="settings-form-actions">
        <Button type="submit" size="sm" disabled={busy || !connectionId}>{member ? 'Use this connection' : 'Turn on'}</Button>
        {member && <Button type="button" size="sm" variant="outline" disabled={busy} onClick={() => void act('DELETE', 'telemetry:handoff-off')}>Turn off</Button>}
      </div>
    </form>}
  </SettingsSection>;
}
