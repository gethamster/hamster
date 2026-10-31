import { useEffect, useRef, useState } from 'react';
import { request, post } from './api';
import { Button } from './components/ui/button';
import { Input } from './components/ui/input';
import { PanelContentHeader } from './components/PanelContentHeader';
import { Field } from './admin/AdminControls';

type Schedule = { enabled: boolean; minute_utc: number };
type UpdateStatus = {
  request_id: string | null; phase: string; error: string | null; updated_at: number;
  installed: { release_id: string; artifacts: Record<string, string> } | null;
  available: { release_id: string; catalog_sha256: string; versions: Record<string, string>; no_change: boolean } | null;
  services: string[]; schedule: Schedule;
};
type Report = { status: UpdateStatus | null; pending: string | null };
const phases: Record<string, string> = {
  checking: 'Checking signed releases…', downloading: 'Downloading and verifying updates…',
  restarting: 'Updating services in dependency order…', verifying: 'Checking service health…',
  ready: 'Update completed.', saved: 'Nightly schedule saved.', checked: 'Update check completed.',
  recovery_required: 'Update recovery is required.', failed: 'The update could not be completed.',
};
export function SystemUpdates() {
  const [report, setReport] = useState<Report | null>(null);
  const [schedule, setSchedule] = useState<Schedule>({ enabled: false, minute_utc: 180 });
  const [dirty, setDirty] = useState(false), [sending, setSending] = useState(false);
  const [error, setError] = useState(''), [loadError, setLoadError] = useState(''), [loading, setLoading] = useState(true);
  const [scheduleRequest, setScheduleRequest] = useState<string | null>(null);
  const revision = useRef(0);
  useEffect(() => {
    let alive = true;
    async function load() {
      const started = revision.current;
      try {
        const value = await request<Report>('/api/v1/system/updates');
        if (alive && started === revision.current) { setReport(value); setLoadError(''); }
      } catch (e) { if (alive) setLoadError(e instanceof Error ? e.message : 'Update status is unavailable.'); }
      finally { if (alive) setLoading(false); }
    }
    void load();
    const timer = window.setInterval(() => void load(), 3000);
    return () => { alive = false; window.clearInterval(timer); };
  }, []);
  useEffect(() => { if (!dirty && report?.status) setSchedule(report.status.schedule); }, [report, dirty]);
  async function act(action: { action: string; [key: string]: unknown }) {
    if (sending || report?.pending) return;
    revision.current += 1;
    setSending(true); setError('');
    try {
      const accepted = await post<{requestId: string}>('/api/v1/system/updates', action);
      setReport(current => ({ status: current?.status ?? null, pending: accepted.requestId }));
      if (action.action === 'schedule') setScheduleRequest(accepted.requestId);
    } catch (e) { setError(e instanceof Error ? e.message : 'The update request could not be saved.'); }
    finally { setSending(false); }
  }
  useEffect(() => {
    if (scheduleRequest && report?.status?.request_id === scheduleRequest && report.status.phase === 'saved') {
      setSchedule(report.status.schedule); setDirty(false); setScheduleRequest(null);
    }
  }, [report, scheduleRequest]);
  const status = report?.status, available = status?.available;
  const busy = sending || !!report?.pending;
  const artifacts = [...new Set([...Object.keys(status?.installed?.artifacts ?? {}), ...Object.keys(available?.versions ?? {})])];
  const time = `${String(Math.floor(schedule.minute_utc / 60)).padStart(2, '0')}:${String(schedule.minute_utc % 60).padStart(2, '0')}`;
  return <section className="grid w-full min-w-0 gap-5">
    <PanelContentHeader title="Updates" />
    {loading && <p role="status">Loading update status…</p>}
    {(error || loadError) && <p role="alert" className="text-sm text-destructive">{error || loadError}</p>}
    {report && <>
      <p className="text-sm">Installed release: {status?.installed?.release_id ?? 'Check for updates to read installed versions.'}</p>
      {available && <p className="text-sm">{available.no_change ? 'This installation is up to date.' : `Available release: ${available.release_id}`}</p>}
      {artifacts.length > 0 && <div className="overflow-x-auto"><table className="w-full text-left text-sm">
        <thead><tr><th scope="col">Component</th><th scope="col">Installed</th><th scope="col">Available</th></tr></thead>
        <tbody>{artifacts.map(name => <tr key={name}><th scope="row" className="py-1 font-medium">{name}</th><td className="break-all pr-3">{status?.installed?.artifacts[name] ?? '—'}</td><td className="break-all">{available?.versions[name] ?? '—'}</td></tr>)}</tbody>
      </table></div>}
      <div className="flex flex-wrap gap-2">
        <Button variant="secondary" disabled={busy || status?.phase === 'recovery_required'} onClick={() => void act({ action: 'check' })}>Check for updates</Button>
        {available && !available.no_change && <Button disabled={busy || status?.phase === 'recovery_required'} onClick={() => void act({ action: 'install', release_id: available.release_id, catalog_sha256: available.catalog_sha256 })}>Download and install</Button>}
      </div>
      <div role="status" aria-live="polite" className="grid gap-1 text-sm">
        <p>{busy ? status && ['checking','downloading','restarting','verifying'].includes(status.phase) ? phases[status.phase] : 'Waiting for the installation updater…' : status ? phases[status.phase] ?? status.phase : 'Updates have not been checked yet.'}</p>
        {busy && status?.services.length ? <p>Services: {status.services.join(', ')}</p> : null}
        {busy && <p>Studio may reconnect while its service updates. You can return to Settings to see the result.</p>}
      </div>
      {status?.error && <p role="alert" className="text-sm text-destructive">{status.error}</p>}
      <form className="grid gap-3" onSubmit={e => { e.preventDefault(); void act({ action: 'schedule', schedule }); }}>
        <h3 className="text-sm font-medium">Nightly updates</h3>
        <label className="flex items-center gap-2 text-sm"><input type="checkbox" checked={schedule.enabled} disabled={busy} onChange={e => { setSchedule({ ...schedule, enabled: e.target.checked }); setDirty(true); }} />Download and install automatically</label>
        <Field label="Nightly time (UTC)"><Input className="[color-scheme:light] dark:[color-scheme:dark]" type="time" required value={time} disabled={busy} onChange={e => {
          const [hour, minute] = e.target.value.split(':').map(Number);
          if (Number.isFinite(hour) && Number.isFinite(minute)) { setSchedule({ ...schedule, minute_utc: hour * 60 + minute }); setDirty(true); }
        }} /></Field>
        <Button className="justify-self-start" variant="secondary" disabled={busy || !dirty} type="submit">Save schedule</Button>
      </form>
    </>}
  </section>;
}
