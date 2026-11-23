import { useEffect, useRef, useState } from 'react';
import { GitBranch } from 'lucide-react';
import { Button } from './components/ui/button';
import { Input } from './components/ui/input';
import { DividedList } from './components/DividedList';
import { DetailRow } from './components/DetailRow';
import { ConfirmInline } from './components/ConfirmInline';
import { CopyValue } from './components/CopyValue';
import { LoadingPulse } from './components/LoadingPulse';
import { SettingsSection, SettingsRow, SettingsStatus } from './components/SettingsSection';
import { Choice, Field, formClass } from './admin/AdminControls';
import {
  createGitConnection, gitSetupLines, loadGitConnections, revokeGitConnection,
  type GitAccess, type GitConnection, type GitConnectionsData, type GitLifetime,
} from './git-connections';
import { userMessage } from './api-errors.mjs';
import { runAction } from './run-action';

const LABEL_MAX = 120;
const ceilings = [{ id: 'write', name: 'Read and push' }, { id: 'read', name: 'Read only' }];
const lifetimes = [{ id: '30', name: '30 days' }, { id: '7', name: '7 days' }];
const day = (at: string) => new Date(at).toLocaleDateString(undefined, { year: 'numeric', month: 'short', day: 'numeric' });

/** Where a connection was last used, or that it never was. */
function lastUse(connection: GitConnection) {
  if (!connection.lastUsedAt) return 'Not used yet';
  const when = new Date(connection.lastUsedAt).toLocaleString();
  return connection.lastUsedAddress ? `Last used ${when} from ${connection.lastUsedAddress}` : `Last used ${when}`;
}

function meta(connection: GitConnection) {
  const access = connection.ceiling === 'write' ? 'Read and push' : 'Read only';
  const ends = connection.status === 'expired' ? `Expired ${day(connection.expiresAt)}` : `Expires ${day(connection.expiresAt)}`;
  return `${access} · Created ${day(connection.createdAt)} · ${ends}`;
}

/**
 * The member's Git connections in Settings > Agents: the personal credentials Git uses for Our Git.
 * The agent kit creates one through the browser; "Create one by hand" is for scripts and people without it.
 */
export function GitConnections() {
  const [data, setData] = useState<GitConnectionsData | null>(null);
  const [loadError, setLoadError] = useState('');
  const [formError, setFormError] = useState('');
  const [busy, setBusy] = useState(false);
  const [adding, setAdding] = useState(false);
  const [label, setLabel] = useState('');
  const [ceiling, setCeiling] = useState<GitConnection['ceiling']>('write');
  const [lifetime, setLifetime] = useState<GitLifetime>(30);
  // The new token, shown once: a failed reload never drops it.
  const [access, setAccess] = useState<GitAccess | null>(null);
  const [revoking, setRevoking] = useState<string | null>(null);
  const mounted = useRef(false);

  useEffect(() => {
    mounted.current = true;
    const controller = new AbortController();
    void reload(controller.signal);
    return () => { mounted.current = false; controller.abort(); };
  }, []);

  async function reload(signal?: AbortSignal) {
    try {
      const next = await loadGitConnections(signal);
      if (mounted.current && !signal?.aborted) { setData(next); setLoadError(''); }
    } catch (failure) {
      if (mounted.current && !signal?.aborted) setLoadError(userMessage(failure));
    }
  }
  async function act(work: () => Promise<void>, toastId?: string) {
    if (busy) return;
    setBusy(true); setFormError('');
    try { await runAction(work, { toastId, onFormError: message => { if (mounted.current) setFormError(message); } }); }
    finally { if (mounted.current) setBusy(false); }
  }
  function close() { setAdding(false); setAccess(null); setLabel(''); setCeiling('write'); setLifetime(30); setFormError(''); }
  function create() {
    void act(async () => {
      const next = await createGitConnection(label.trim(), ceiling, lifetime);
      if (!mounted.current) return;
      setAccess(next);
      await reload();
    });
  }
  function revoke(connection: GitConnection) {
    void act(async () => {
      try { await revokeGitConnection(connection.id); }
      catch (failure) { throw new Error(`Couldn't revoke ${connection.label}: ${userMessage(failure)}`); }
      if (mounted.current) setRevoking(null);
      await reload();
    }, 'git:revoke');
  }

  const listed = data?.connections.filter(connection => connection.status !== 'revoked') ?? [];
  const toggle = <Button variant={adding ? 'default' : 'secondary'} size="sm" aria-expanded={adding} disabled={busy || !data} onClick={() => adding ? close() : (setAdding(true), setRevoking(null))}>Create one by hand</Button>;

  return <SettingsSection label="Git connections" actions={toggle} aria-busy={busy}
    description="Git uses these to clone and push Our Git repositories as you. Each one has your current project permissions and nothing more. The Hamster agent kit creates one when Git first asks for it.">
    {formError && <p role="alert" className="text-sm text-destructive">{formError}</p>}
    {!data && !loadError && <LoadingPulse label="Loading Git connections…" />}
    {!data && loadError && <div className="grid gap-2"><p role="alert" className="text-sm text-destructive">{loadError}</p>
      <Button variant="secondary" size="sm" className="justify-self-start" onClick={() => void act(() => reload())}>Try again</Button></div>}
    {adding && data && <div role="group" aria-label="Create Git connection" className={formClass}>
      {!access ? <>
        <Field label="Name"><Input value={label} maxLength={LABEL_MAX} placeholder="Build server" autoFocus disabled={busy} onChange={event => setLabel(event.target.value)} /></Field>
        <Choice label="Access" items={ceilings} value={ceiling} disabled={busy} onValueChange={value => setCeiling(value === 'read' ? 'read' : 'write')} />
        <Choice label="Expires after" items={lifetimes} value={String(lifetime)} disabled={busy} onValueChange={value => setLifetime(value === '7' ? 7 : 30)} />
        <div className="flex flex-wrap gap-2">
          <Button size="sm" disabled={busy || !label.trim()} onClick={create}>Create token</Button>
          <Button size="sm" variant="ghost" disabled={busy} onClick={close}>Cancel</Button>
        </div>
      </> : <div role="group" aria-label="New Git token" className="grid grid-cols-1 gap-3 text-sm">
        <DividedList as="div" card><SettingsRow label="Token" control={<CopyValue value={access.token} label="Token" secret disabled={busy} toastId="git:copy-token" />} /></DividedList>
        <p className="text-muted-foreground">Copy the token now. Studio shows the token only one time.</p>
        <p>Copy the clone address from the project's Source page. Then run:</p>
        <pre className="overflow-x-auto rounded-md bg-muted p-3 font-mono text-xs">{gitSetupLines(data.gitUrl).join('\n')}</pre>
        <p className="text-muted-foreground">When Git asks for a password, paste the token. Your Git credential helper keeps it until the token expires on {day(access.connection.expiresAt)}.</p>
        <Button variant="secondary" className="justify-self-start" disabled={busy} onClick={close}>Done</Button>
      </div>}
    </div>}
    {data && !listed.length && !access && <SettingsStatus label="No Git connections" />}
    {data && listed.length > 0 && <DividedList card>{listed.map(connection => <DetailRow key={connection.id} icon={<GitBranch size={16} />} title={connection.label} meta={meta(connection)}
      actions={<Button variant={revoking === connection.id ? 'default' : 'secondary'} size="sm" disabled={busy} aria-expanded={revoking === connection.id} onClick={() => setRevoking(revoking === connection.id ? null : connection.id)}>Revoke</Button>}
      panel={revoking === connection.id && <ConfirmInline label={`Revoke ${connection.label}`}
        message={`Revoke ${connection.label}? Git stops accepting its token at the next clone, fetch or push. You cannot undo this.`}
        confirmLabel="Revoke" busy={busy} onCancel={() => setRevoking(null)} onConfirm={() => revoke(connection)} />}>
      <p className="text-sm text-muted-foreground">{lastUse(connection)}</p>
    </DetailRow>)}</DividedList>}
  </SettingsSection>;
}
