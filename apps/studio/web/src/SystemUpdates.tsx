import { useEffect, useRef, useState } from 'react';
import { request, post } from './api';
import { DividedList } from './components/DividedList';
import { SettingsRow, SettingsStatus } from './components/SettingsSection';
import { Button } from './components/ui/button';
import { Input } from './components/ui/input';
import { PanelContentHeader } from './components/PanelContentHeader';
import { LoadingPulse } from './components/LoadingPulse';
import { Choice, Field, formClass } from './admin/AdminControls';
import { singleFlight } from './single-flight.mjs';
import { updateFailed } from './update-phase.mjs';
import { failedReadOutcome, isAccessRefusal, userMessage } from "./api-errors.mjs";
import { toast } from './components/ui/sonner';
import { runAction } from './run-action';

type Schedule = { enabled: boolean; minute_utc: number };
type UpdatePolicy = 'automatic' | 'nightly' | 'manual';
const policies: { id: UpdatePolicy; name: string }[] = [
  { id: 'automatic', name: 'Automatic' },
  { id: 'nightly', name: 'Nightly' },
  { id: 'manual', name: 'Manual' },
];
type Track = 'general-release' | 'early-release' | 'developer-preview';
const tracks: { id: Track; name: string }[] = [
  { id: 'general-release', name: 'General release' },
  { id: 'early-release', name: 'Early release' },
  { id: 'developer-preview', name: 'Developer preview' },
];
type UpdateStatus = {
  request_id: string | null; phase: string; error: string | null; updated_at: number;
  installed: { release_id: string; artifacts: Record<string, string> } | null;
  available: { release_id: string; catalog_sha256: string; versions: Record<string, string>; no_change: boolean } | null;
  services: string[]; schedule: Schedule;
  track: Track; installed_track: Track | null; manifest_digest: string | null;
  automatic_updates: boolean;
};
type Report = { status: UpdateStatus | null; pending: string | null; supported_actions?: string[] };
type Features = { track: Track | null; manifest_digest: string | null; flags: Record<string, boolean> };
type ReleaseDetails = { track: Track; manifest_digest: string; artifact_digests: Record<string, string>; feature_flags: Record<string, boolean> };
const phases: Record<string, string> = {
  checking: 'Checking signed releases…', downloading: 'Downloading and verifying updates…',
  restarting: 'Updating services in dependency order…', verifying: 'Checking service health…',
  ready: 'Update completed.', saved: 'Update settings saved.', checked: 'Update check completed.',
  recovery_required: 'Update recovery is required.', failed: 'The update could not be completed.',
  frozen: 'Docker is no longer updated. This installation stays on its current release. Reinstall with the native installer.',
};
export function SystemUpdates() {
  const [report, setReport] = useState<Report | null>(null);
  const [schedule, setSchedule] = useState<Schedule>({ enabled: false, minute_utc: 180 });
  const [policy, setPolicy] = useState<UpdatePolicy>('automatic');
  const [dirty, setDirty] = useState(false), [sending, setSending] = useState(false);
  const [loadError, setLoadError] = useState(''), [loading, setLoading] = useState(true);
  const [formError, setFormError] = useState<{ form: 'track' | 'policy'; message: string } | null>(null);
  const [scheduleRequest, setScheduleRequest] = useState<string | null>(null);
  const [track, setTrack] = useState<Track>('general-release'), [trackDirty, setTrackDirty] = useState(false);
  const [trackRequest, setTrackRequest] = useState<string | null>(null);
  const [features, setFeatures] = useState<Features | null>(null);
  const [details, setDetails] = useState<ReleaseDetails | null>(null), [loadingDetails, setLoadingDetails] = useState(false);
  const [detailsError, setDetailsError] = useState('');
  const revision = useRef(0);
  // Refs, because the poll closure outlives this render.
  const shown = useRef(report); shown.current = report;
  const shownFeatures = useRef(features); shownFeatures.current = features;
  useEffect(() => {
    let alive = true;
    const load = singleFlight(async () => {
      const started = revision.current;
      try {
        const value = await request<Report>('/api/v1/system/updates');
        let effective: Features | null = null;
        let featureFailure: unknown = null;
        try { effective = await request<Features>('/api/v1/system/features'); }
        catch (cause) { featureFailure = cause; }
        if (alive && started === revision.current) {
          setReport(value);
          if (featureFailure === null) {
            setFeatures(effective); setLoadError('');
            setDetails(current => current?.manifest_digest === effective?.manifest_digest && effective?.flags['studio.release-details'] === true ? current : null);
          }
          else {
            const outcome = failedReadOutcome(featureFailure, { shown: !!shownFeatures.current, started: false });
            if (outcome === 'refused') { setFeatures(null); setDetails(null); setLoadError(userMessage(featureFailure, 'Release features are unavailable. Refresh the page.')); }
            else if (outcome === 'in-place') setLoadError(userMessage(featureFailure, 'Release features are unavailable. Refresh the page.'));
          }
        }
      } catch (e) {
        if (!alive) return;
        const outcome = failedReadOutcome(e, { shown: !!shown.current, started: false });
        if (outcome === 'refused') { setReport(null); setFeatures(null); setDetails(null); setLoadError(userMessage(e, 'Update status is unavailable. Refresh the page.')); }
        else if (outcome === 'in-place') setLoadError(userMessage(e, 'Update status is unavailable. Refresh the page.'));
      }
      finally { if (alive) setLoading(false); }
    });
    void load();
    const timer = window.setInterval(() => void load(), 3000);
    return () => { alive = false; window.clearInterval(timer); };
  }, []);
  useEffect(() => {
    if (!dirty && report?.status) {
      setSchedule(report.status.schedule);
      setPolicy(report.status.automatic_updates ? 'automatic' : report.status.schedule.enabled ? 'nightly' : 'manual');
    }
  }, [report, dirty]);
  useEffect(() => { if (!trackDirty && report?.status) setTrack(report.status.track ?? 'general-release'); }, [report, trackDirty]);
  async function act(action: { action: string; [key: string]: unknown }, form?: 'track' | 'policy') {
    if (sending || report?.pending) return;
    revision.current += 1;
    setSending(true); setFormError(null);
    try {
      await runAction(async () => {
        const accepted = await post<{requestId: string}>('/api/v1/system/updates', action);
        setReport(current => ({ status: current?.status ?? null, pending: accepted.requestId, supported_actions: current?.supported_actions }));
        if (action.action === 'schedule' || action.action === 'automatic') setScheduleRequest(accepted.requestId);
        if (action.action === 'track') setTrackRequest(accepted.requestId);
      }, { toastId: form ? undefined : 'updates:action', onFormError: message => setFormError({ form: form!, message }), describe: e => userMessage(e, 'The update request could not be saved. Refresh the page.') });
    } finally { setSending(false); }
  }
  useEffect(() => {
    if (scheduleRequest && report?.status?.request_id === scheduleRequest && report.status.phase === 'saved') {
      setSchedule(report.status.schedule);
      setPolicy(report.status.automatic_updates ? 'automatic' : report.status.schedule.enabled ? 'nightly' : 'manual');
      setDirty(false); setScheduleRequest(null);
    }
  }, [report, scheduleRequest]);
  useEffect(() => {
    if (trackRequest && report?.status?.request_id === trackRequest && report.status.phase === 'saved') {
      setTrack(report.status.track); setTrackDirty(false); setTrackRequest(null);
    }
  }, [report, trackRequest]);
  async function loadDetails() {
    setLoadingDetails(true); setDetailsError('');
    try { setDetails(await request<ReleaseDetails>('/api/v1/system/release-details')); toast.dismiss('updates:details'); }
    catch (cause) {
      const message = userMessage(cause, 'Release details are unavailable. Refresh the page.');
      if (isAccessRefusal(cause)) setDetailsError(message);
      else toast.error(message, { id: 'updates:details' });
    }
    finally { setLoadingDetails(false); }
  }
  const status = report?.status, available = status?.available;
  const manifestDigest = features?.manifest_digest ?? status?.manifest_digest;
  const supports = (action: string) => !report?.supported_actions || report.supported_actions.includes(action);
  const busy = sending || !!report?.pending;
  const artifacts = [...new Set([...Object.keys(status?.installed?.artifacts ?? {}), ...Object.keys(available?.versions ?? {})])];
  const time = `${String(Math.floor(schedule.minute_utc / 60)).padStart(2, '0')}:${String(schedule.minute_utc % 60).padStart(2, '0')}`;
  return <section className="grid w-full min-w-0 gap-5">
    <PanelContentHeader title="Updates" />
    {loading && <LoadingPulse label="Loading update status…" />}
    {loadError && <p role="alert" className="text-sm text-destructive">{loadError}</p>}
    {report && <>
      {supports('track') ? <form className={formClass} aria-describedby={formError?.form === 'track' ? 'update-track-error' : undefined} onSubmit={event => { event.preventDefault(); void act({ action: 'track', track }, 'track'); }}>
        <Choice label="Release track" items={tracks} value={track} disabled={busy} onValueChange={value => {
          setTrack(value as Track); setTrackDirty(true);
        }} />
        <Button className="justify-self-start" variant="secondary" disabled={busy || !trackDirty} type="submit">Save track</Button>
        {formError?.form === 'track' && <p id="update-track-error" role="alert" className="text-sm text-destructive">{formError.message}</p>}
      </form> : <SettingsStatus label="Release track" description={tracks.find(item => item.id === track)?.name} />}
      {status?.installed?.release_id ? <p className="text-sm">Installed release: {status.installed.release_id}</p> : <SettingsStatus label="Installed release" description="Not checked" />}
      {status?.installed_track && status.installed_track !== status.track && <p className="text-sm">Installed track: {tracks.find(item => item.id === status.installed_track)?.name}. Waiting for a compatible update on the selected track.</p>}
      {manifestDigest && <DividedList as="div" role="group" card aria-label="Installed configuration">
        <SettingsRow label="Manifest digest" description={<span className="break-all">{manifestDigest}</span>} />
        {features && Object.entries(features.flags).map(([name, enabled]) => <SettingsRow key={name} label={name} control={enabled ? 'Enabled' : 'Disabled'} />)}
      </DividedList>}
      {available && <p className="text-sm">{available.no_change ? 'This installation is up to date.' : `Available release: ${available.release_id}`}</p>}
      {artifacts.length > 0 && <div className="overflow-x-auto"><table className="w-full text-left text-sm">
        <thead><tr><th scope="col">Component</th><th scope="col">Installed</th><th scope="col">Available</th></tr></thead>
        <tbody>{artifacts.map(name => <tr key={name}><th scope="row" className="py-1 font-medium">{name}</th><td className="break-all pr-3">{status?.installed?.artifacts[name] || '—'}</td><td className="break-all">{available?.versions[name] || '—'}</td></tr>)}</tbody>
      </table></div>}
      <div className="flex flex-wrap gap-2">
        {supports('check') && <Button variant="secondary" disabled={busy || status?.phase === 'recovery_required'} onClick={() => void act({ action: 'check' })}>Check for updates</Button>}
        {supports('install') && available && !available.no_change && <Button disabled={busy || status?.phase === 'recovery_required'} onClick={() => void act({ action: 'install', release_id: available.release_id, catalog_sha256: available.catalog_sha256 })}>Download and install</Button>}
      </div>
      {(status || busy) && <div role="status" aria-live="polite" className="grid gap-1 text-sm">
        <p>{busy ? status && ['checking','downloading','restarting','verifying'].includes(status.phase) ? phases[status.phase] : 'Waiting for the installation updater…' : status ? phases[status.phase] ?? status.phase : 'Updates have not been checked yet.'}</p>
        {busy && status?.services.length ? <p>Services: {status.services.join(', ')}</p> : null}
        {status?.error && !updateFailed(status.phase) && <p>{status.error}</p>}
        {busy && <p>Studio may reconnect while its service updates. You can return to Settings to see the result.</p>}
      </div>}
      {status?.error && updateFailed(status.phase) && <p role="alert" className="text-sm text-destructive">{status.error}</p>}
      {features?.flags['studio.release-details'] === true && <div className="grid gap-3">
        <Button className="justify-self-start" variant="ghost" disabled={loadingDetails} aria-expanded={!!details} onClick={() => details ? setDetails(null) : void loadDetails()}>{details ? 'Hide release details' : 'Show release details'}</Button>
        {details && <div role="group" className="grid gap-3 text-sm" aria-label="Release details">
          <DividedList as="div" card>{Object.entries(details.artifact_digests).map(([component, digest]) => <SettingsRow key={component} label={component} description={<span className="break-all">{digest}</span>} />)}</DividedList>
        </div>}
        {detailsError && <p role="alert" className="text-sm text-destructive">{detailsError}</p>}
      </div>}
      {supports('schedule') ? <form className={formClass} aria-describedby={formError?.form === 'policy' ? 'update-policy-error' : undefined} onSubmit={event => {
        event.preventDefault();
        void act(policy === 'automatic' ? { action: 'automatic' } : { action: 'schedule', schedule: { ...schedule, enabled: policy === 'nightly' } }, 'policy');
      }}>
        <Choice label="Update policy" items={policies} value={policy} disabled={busy} onValueChange={value => { setPolicy(value as UpdatePolicy); setDirty(true); }} />
        {policy === 'nightly' && <Field label="Nightly time (UTC)"><Input className="[color-scheme:light] dark:[color-scheme:dark]" type="time" required value={time} disabled={busy} onChange={e => {
          const [hour, minute] = e.target.value.split(':').map(Number);
          if (Number.isFinite(hour) && Number.isFinite(minute)) { setSchedule({ ...schedule, minute_utc: hour * 60 + minute }); setDirty(true); }
        }} /></Field>}
        <Button className="justify-self-start" variant="secondary" disabled={busy || !dirty} type="submit">Save update policy</Button>
        {formError?.form === 'policy' && <p id="update-policy-error" role="alert" className="text-sm text-destructive">{formError.message}</p>}
      </form> : <div className="grid gap-3 text-sm">
        <p>Update policy: {policies.find(item => item.id === policy)?.name}</p>
        {supports('automatic') && policy !== 'automatic' && <Button className="justify-self-start" variant="secondary" disabled={busy} onClick={() => void act({ action: 'automatic' })}>Use automatic updates</Button>}
      </div>}
    </>}
  </section>;
}
