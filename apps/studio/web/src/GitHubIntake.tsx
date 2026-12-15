import { useId, useState } from 'react';
import { request } from './api';
import { isAccessRefusal, userMessage } from './api-errors.mjs';
import { DividedList } from './components/DividedList';
import { LoadingPulse } from './components/LoadingPulse';
import { PillPicker } from './components/PillPicker';
import { SettingsActions, SettingsNote, SettingsRow, SettingsSection } from './components/SettingsSection';
import { Button } from './components/ui/button';
import { Switch } from './components/ui/switch';
import { useMountEffect } from './hooks/useMountEffect';
import { runAction } from './run-action';

const events = [
  ['issues', 'New issues'], ['comments', 'Issue comments'], ['pulls', 'Pull requests'],
  ['reviews', 'Reviews'], ['failures', 'CI failures'],
] as const;
const actions = [
  { value: 'open', label: 'Open or update' },
  { value: 'push', label: 'Update only' },
  { value: 'off', label: 'Ignore' },
];
type Routes = Record<typeof events[number][0], 'open' | 'push' | 'off'> & { bugsOnly: boolean };
type Repository = { repositoryId: string; name: string; enabled: boolean; paused: boolean; routes: Routes };
type Intake = { canManage: boolean; repositories: Repository[] };

export function GitHubIntake({ orgId, projectId }: { orgId: string; projectId: string }) {
  const path = `/api/v1/organizations/${encodeURIComponent(orgId)}/projects/${encodeURIComponent(projectId)}/telemetry/github`;
  const [intake, setIntake] = useState<Intake>();
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const [editing, setEditing] = useState<{ id: string; routes: Routes }>();
  const errorId = useId();
  useMountEffect(() => {
    const abort = new AbortController();
    request<Intake>(path, { signal: abort.signal })
      .then(data => { if (!abort.signal.aborted) setIntake(data); })
      .catch(failure => { if (!abort.signal.aborted) setError(userMessage(failure)); });
    return () => abort.abort();
  });

  async function save({ repositoryId, enabled, routes }: Repository) {
    if (busy) return;
    setBusy(true);
    setError('');
    try {
      await runAction(async () => {
        setIntake(await request<Intake>(path, { method: 'PUT', body: JSON.stringify({ repositoryId, enabled, routes }) }));
        setEditing(undefined);
      }, {
        toastId: editing ? undefined : 'telemetry:github',
        onFormError: setError, onUncertain: setError,
        describe: failure => {
          if (!isAccessRefusal(failure)) return userMessage(failure);
          setIntake(undefined);
          setEditing(undefined);
          setError(userMessage(failure));
          return null;
        },
      });
    } finally { setBusy(false); }
  }

  return <SettingsSection label="GitHub intake" aria-busy={busy || (!intake && !error)}
    description={intake?.repositories?.length ? 'Signals opens Threads and adds comments as the member who turns on intake.' : undefined}>
    {!intake && !error && <LoadingPulse label="Loading repositories…" />}
    {error && <p id={errorId} role="alert" className="text-sm text-destructive">{error}</p>}
    {intake && (!intake.repositories?.length
      ? <SettingsNote>Select a GitHub repository in Source to receive findings.</SettingsNote>
      : <DividedList card>{intake.repositories.map(repo => {
        const { name, repositoryId, enabled, paused } = repo;
        const draft = editing?.id === repositoryId ? editing.routes : undefined;
        const editable = intake.canManage && !paused;
        return <SettingsRow key={repositoryId} label={name}
          description={paused ? 'Paused. Reconnect this repository in Source.' : enabled ? 'On' : 'Off'}
          control={<>
            <Button type="button" size="sm" variant="ghost" aria-expanded={!!draft} aria-label={`Routing for ${name}`}
              disabled={busy || (!!editing && !draft)}
              onClick={() => { setError(''); setEditing(draft ? undefined : { id: repositoryId, routes: repo.routes }); }}>Routing</Button>
            {intake.canManage && <Switch checked={enabled} disabled={busy || !!editing} aria-label={`GitHub intake for ${name}`}
              onCheckedChange={value => void save({ ...repo, enabled: value })} />}
          </>}>
          {draft && <form className="grid min-w-0 gap-3" aria-describedby={error ? errorId : undefined}
            onSubmit={event => { event.preventDefault(); if (editable) void save({ ...repo, routes: draft }); }}>
            <p className="text-sm text-muted-foreground">Events update the Thread linked to the issue, pull request or Change. Choose which events can open a new Thread.</p>
            {events.map(([key, label]) => <div key={key} className="flex flex-wrap items-center justify-between gap-2">
              {label}
              <PillPicker ariaLabel={label} options={actions} value={draft[key]} disabled={!editable || busy}
                onChange={value => setEditing({ id: repositoryId, routes: { ...draft, [key]: value } })} />
            </div>)}
            {draft.issues !== 'off' && <div className="flex items-center justify-between gap-2">
              Only issues labeled bug
              <Switch aria-label="Only issues labeled bug" checked={draft.bugsOnly} disabled={!editable || busy}
                onCheckedChange={bugsOnly => setEditing({ id: repositoryId, routes: { ...draft, bugsOnly } })} />
            </div>}
            {editable && <SettingsActions busy={busy} onCancel={() => { setError(''); setEditing(undefined); }} />}
          </form>}
        </SettingsRow>;
      })}</DividedList>)}
  </SettingsSection>;
}
