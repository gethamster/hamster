import { useEffect, useRef, useState } from 'react';
import { request, post } from './api';
import { DividedList } from './components/DividedList';
import { SettingsRow, SettingsStatus } from './components/SettingsSection';
import { Button } from './components/ui/button';
import { Input } from './components/ui/input';
import { PanelContentHeader } from './components/PanelContentHeader';
import { LoadingPulse } from './components/LoadingPulse';
import { Shimmer } from './components/Shimmer';
import { EvidenceDialog } from './components/EvidenceDialog';
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from './components/ui/table';
import { Choice, Field, formClass } from './admin/AdminControls';
import { singleFlight } from './single-flight.mjs';
import { updateFailed } from './update-phase.mjs';
import { failedReadOutcome, isAccessRefusal, userMessage } from "./api-errors.mjs";
import { toast } from './components/ui/sonner';
import { runAction } from './run-action';
import { PRODUCT_NAME } from './product-name.mjs';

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
  recovery_required: 'Update recovery is required.', failed: 'The update could not be completed.',
  frozen: 'Docker is no longer updated. This installation stays on its current release. Reinstall with the native installer.',
};
export function SystemUpdates() {
  const [report, setReport] = useState<Report | null>(null);
  const [schedule, setSchedule] = useState<Schedule>({ enabled: false, minute_utc: 180 });
  const [policy, setPolicy] = useState<UpdatePolicy>('automatic');
  const [dirty, setDirty] = useState(false), [sending, setSending] = useState(false);
  const [loadError, setLoadError] = useState(''), [loading, setLoading] = useState(true);
  // Whether the last read answered: a failed one keeps the report on screen, but its phase may be over.
  const [fresh, setFresh] = useState(true);
  const [formError, setFormError] = useState<{ form: 'track' | 'policy'; message: string; requestId?: string } | null>(null);
  const [sendingForm, setSendingForm] = useState<'track' | 'policy' | null>(null);
  const [installRequest, setInstallRequest] = useState<string | null>(null);
  const operating = useRef(false);
  const [scheduleRequest, setScheduleRequest] = useState<string | null>(null);
  const [track, setTrack] = useState<Track>('general-release'), [trackDirty, setTrackDirty] = useState(false);
  const [trackRequest, setTrackRequest] = useState<string | null>(null);
  const [features, setFeatures] = useState<Features | null>(null);
  const [details, setDetails] = useState<ReleaseDetails | null>(null), [loadingDetails, setLoadingDetails] = useState(false);
  const [detailsError, setDetailsError] = useState('');
  const [actionError, setActionError] = useState('');
  const revision = useRef(0);
  // Refs, because the poll closure outlives this render.
  const shown = useRef(report); shown.current = report;
  const shownFeatures = useRef(features); shownFeatures.current = features;
  const alive = useRef(true);
  useEffect(() => {
    alive.current = true;
    return () => { alive.current = false; };
  }, []);
  const loadRef = useRef<(() => Promise<void>) | null>(null);
  if (!loadRef.current) {
    loadRef.current = singleFlight(async () => {
      const started = revision.current;
      try {
        const value = await request<Report>('/api/v1/system/updates');
        let effective: Features | null = null;
        let featureFailure: unknown = null;
        try { effective = await request<Features>('/api/v1/system/features'); }
        catch (cause) { featureFailure = cause; }
        if (alive.current && started === revision.current) {
          setReport(value); setFresh(true);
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
        if (!alive.current) return;
        setFresh(false);
        const outcome = failedReadOutcome(e, { shown: !!shown.current, started: false });
        if (outcome === 'refused') { setReport(null); setFeatures(null); setDetails(null); setLoadError(userMessage(e, 'Update status is unavailable. Refresh the page.')); }
        else if (outcome === 'in-place') setLoadError(userMessage(e, 'Update status is unavailable. Refresh the page.'));
      }
      finally { if (alive.current) setLoading(false); }
    });
  }
  const load = loadRef.current;
  const shouldPoll = Boolean(
    report?.pending
    || scheduleRequest
    || trackRequest
    || installRequest
    || (report?.status && ['checking', 'downloading', 'restarting', 'verifying'].includes(report.status.phase)),
  );
  useEffect(() => {
    void load();
    const onVisibilityChange = () => {
      if (!document.hidden) void load();
    };
    document.addEventListener('visibilitychange', onVisibilityChange);
    return () => { document.removeEventListener('visibilitychange', onVisibilityChange); };
  }, [load]);
  useEffect(() => {
    if (!shouldPoll) return;
    const timer = window.setInterval(() => {
      if (!document.hidden) void load();
    }, 3000);
    return () => { window.clearInterval(timer); };
  }, [shouldPoll, load]);
  useEffect(() => {
    if (!dirty && report?.status) {
      setSchedule(report.status.schedule);
      setPolicy(report.status.automatic_updates ? 'automatic' : report.status.schedule.enabled ? 'nightly' : 'manual');
    }
  }, [report, dirty]);
  useEffect(() => { if (!trackDirty && report?.status) setTrack(report.status.track ?? 'general-release'); }, [report, trackDirty]);
  async function act(action: { action: string; [key: string]: unknown }, form?: 'track' | 'policy') {
    if (operating.current || report?.pending || scheduleRequest || trackRequest || installRequest) return;
    operating.current = true;
    revision.current += 1;
    setSending(true); setSendingForm(form ?? null); setFormError(null); setActionError('');
    try {
      await runAction(async () => {
        const accepted = await post<{requestId: string}>('/api/v1/system/updates', action);
        setReport(current => ({ status: current?.status ?? null, pending: accepted.requestId, supported_actions: current?.supported_actions }));
        if (action.action === 'schedule' || action.action === 'automatic') setScheduleRequest(accepted.requestId);
        if (action.action === 'track') setTrackRequest(accepted.requestId);
        if (action.action === 'install') setInstallRequest(accepted.requestId);
      }, { toastId: form ? undefined : 'updates:action', onFormError: message => setFormError({ form: form!, message }), onUncertain: message => {
        if (form) setFormError({form, message}); else setActionError(message);
      }, describe: e => userMessage(e, 'The update request could not be saved. Refresh the page.') });
    } finally { operating.current = false; setSending(false); setSendingForm(null); }
  }
  useEffect(() => {
    const status = report?.status;
    if (!status) return;
    if (scheduleRequest && status.request_id === scheduleRequest) {
      if (status.phase === 'saved') {
        setSchedule(status.schedule);
        setPolicy(status.automatic_updates ? 'automatic' : status.schedule.enabled ? 'nightly' : 'manual');
        setDirty(false); setScheduleRequest(null);
      } else if (updateFailed(status.phase)) {
        setFormError({ form: 'policy', message: status.error || phases[status.phase], requestId: scheduleRequest });
        setScheduleRequest(null);
      }
    }
    if (trackRequest && status.request_id === trackRequest) {
      if (status.phase === 'saved') { setTrack(status.track); setTrackDirty(false); setTrackRequest(null); }
      else if (updateFailed(status.phase)) {
        setFormError({ form: 'track', message: status.error || phases[status.phase], requestId: trackRequest });
        setTrackRequest(null);
      }
    }
    if (installRequest && status.request_id === installRequest && (['ready', 'checked', 'frozen'].includes(status.phase) || updateFailed(status.phase))) {
      if (status.phase === 'ready') toast.success('Update completed.', { id: 'updates:completed' });
      setInstallRequest(null);
    }
  }, [report, scheduleRequest, trackRequest, installRequest]);
  function savePolicy(nextPolicy = policy, nextSchedule = schedule) {
    void act(nextPolicy === 'automatic' ? { action: 'automatic' } : { action: 'schedule', schedule: { ...nextSchedule, enabled: nextPolicy === 'nightly' } }, 'policy');
  }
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
  const busy = sending || !!report?.pending || !!scheduleRequest || !!trackRequest || !!installRequest || !!status && ['checking', 'downloading', 'restarting', 'verifying'].includes(status.phase);
  const artifacts = [...new Set([...Object.keys(status?.installed?.artifacts ?? {}), ...Object.keys(available?.versions ?? {})])];
  const preferencePending = !!sendingForm || !!scheduleRequest || !!trackRequest;
  const runningPhase = status && ['checking', 'downloading', 'restarting', 'verifying'].includes(status.phase) ? phases[status.phase] : null;
  const operationMessage = runningPhase || (!preferencePending && busy ? 'Waiting for the installation updater…' : status && !updateFailed(status.phase) ? phases[status.phase] : null);
  const statusError = status?.error && formError?.requestId !== status.request_id ? status.error : null;
  const preferenceFailure = status && (scheduleRequest && status.request_id === scheduleRequest || trackRequest && status.request_id === trackRequest);
  const phaseFailure = status && updateFailed(status.phase) && !preferenceFailure && formError?.requestId !== status.request_id ? statusError || phases[status.phase] : null;
  const time = `${String(Math.floor(schedule.minute_utc / 60)).padStart(2, '0')}:${String(schedule.minute_utc % 60).padStart(2, '0')}`;
  return <section className="grid w-full min-w-0 gap-5">
    <PanelContentHeader title="Updates" actions={report && supports('check') && <Button size="sm" variant="secondary" disabled={busy || status?.phase === 'recovery_required'} onClick={() => void act({ action: 'check' })}>Check for updates</Button>} />
    {loading && <LoadingPulse label="Loading update status…" />}
    {loadError && <p role="alert" className="text-sm text-destructive">{loadError}</p>}
    {actionError && <p role="alert" className="text-sm text-destructive">{actionError}</p>}
    {report && <>
      {supports('track') ? <form className={formClass} aria-describedby={formError?.form === 'track' ? 'update-track-error' : undefined} onSubmit={event => { event.preventDefault(); void act({ action: 'track', track }, 'track'); }}>
        <Choice label="Release track" items={tracks} value={track} disabled={busy} onValueChange={value => {
          const next = value as Track; setTrack(next); setTrackDirty(true); void act({ action: 'track', track: next }, 'track');
        }} />
        {(sendingForm === 'track' || trackRequest) && <p role="status" className="text-sm text-muted-foreground">Saving release track…</p>}
        {formError?.form === 'track' && <div id="update-track-error" role="alert" className="grid gap-2 text-sm text-destructive"><p>{formError.message}</p><Button type="button" variant="secondary" size="sm" className="justify-self-start" disabled={busy} onClick={() => void act({ action: 'track', track }, 'track')}>Try again</Button></div>}
      </form> : <SettingsStatus label="Release track" description={tracks.find(item => item.id === track)?.name} />}
      {status?.installed_track && status.installed_track !== status.track && <p className="text-sm">Installed track: {tracks.find(item => item.id === status.installed_track)?.name}. Waiting for a compatible update on the selected track.</p>}
      {available && <SettingsStatus label={available.no_change ? 'This installation is up to date.' : 'An update is available.'}
        action={supports('install') && !available.no_change && <Button size="sm" disabled={busy || status?.phase === 'recovery_required'} onClick={() => void act({ action: 'install', release_id: available.release_id, catalog_sha256: available.catalog_sha256 })}>Download and install</Button>} />}
      {(operationMessage || statusError && !updateFailed(status!.phase)) && <div role="status" aria-live="polite" className="grid gap-1 text-sm">
        {operationMessage && <p><Shimmer active={!!runningPhase && fresh}>{operationMessage}</Shimmer></p>}
        {runningPhase && status?.services.length ? <p>Services: {status.services.join(', ')}</p> : null}
        {statusError && !updateFailed(status!.phase) && <p>{statusError}</p>}
        {runningPhase && status?.phase !== 'checking' && <p>{PRODUCT_NAME} may reconnect while its service updates. You can return to Settings to see the result.</p>}
      </div>}
      {phaseFailure && !preferencePending && <p role="alert" className="text-sm text-destructive">{phaseFailure}</p>}
      {(manifestDigest || artifacts.length > 0 || features?.flags['studio.release-details']) && <EvidenceDialog label="Release details" onOpenChange={open => {
        if (open && features?.flags['studio.release-details'] === true && !details && !loadingDetails) void loadDetails();
      }}>
        <DividedList as="div" role="group" card aria-label="Installed configuration">
          {status?.installed?.release_id && <SettingsRow label="Installed release" description={status.installed.release_id} />}
          {available && <SettingsRow label="Available release" description={available.release_id} />}
          {manifestDigest && <SettingsRow label="Manifest digest" description={<span className="break-all">{manifestDigest}</span>} />}
          {features && Object.entries(features.flags).map(([name, enabled]) => <SettingsRow key={name} label={name} control={enabled ? 'Enabled' : 'Disabled'} />)}
        </DividedList>
        {artifacts.length > 0 && <Table aria-label="Component versions" surface="plain">
          <TableHeader><TableRow><TableHead scope="col">Component</TableHead><TableHead scope="col">Installed</TableHead><TableHead scope="col">Available</TableHead></TableRow></TableHeader>
          <TableBody>{artifacts.map(name => <TableRow key={name}><TableHead scope="row">{name}</TableHead><TableCell className="break-all">{status?.installed?.artifacts[name] || '—'}</TableCell><TableCell className="break-all">{available?.versions[name] || '—'}</TableCell></TableRow>)}</TableBody>
        </Table>}
        {loadingDetails && <LoadingPulse label="Loading artifact digests…" />}
        {details && <DividedList as="div" card aria-label="Artifact digests">{Object.entries(details.artifact_digests).map(([component, digest]) => <SettingsRow key={component} label={component} description={<span className="break-all">{digest}</span>} />)}</DividedList>}
        {detailsError && <p role="alert" className="text-sm text-destructive">{detailsError}</p>}
      </EvidenceDialog>}
      {supports('schedule') ? <form className={formClass} aria-describedby={formError?.form === 'policy' ? 'update-policy-error' : undefined} onSubmit={event => { event.preventDefault(); savePolicy(); }}>
        <Choice label="Update policy" items={policies} value={policy} disabled={busy} onValueChange={value => {
          const next = value as UpdatePolicy; setPolicy(next); setDirty(true); savePolicy(next);
        }} />
        {policy === 'nightly' && <Field label="Nightly time (UTC)"><Input className="[color-scheme:light] dark:[color-scheme:dark]" type="time" required value={time} disabled={busy}
          onBlur={() => { if (dirty && !busy && schedule.minute_utc !== status?.schedule.minute_utc) savePolicy(); }} onChange={event => {
          const [hour, minute] = event.target.value.split(':').map(Number);
          if (Number.isFinite(hour) && Number.isFinite(minute)) { setSchedule({ ...schedule, minute_utc: hour * 60 + minute }); setDirty(true); }
        }} /></Field>}
        {(sendingForm === 'policy' || scheduleRequest) && <p role="status" className="text-sm text-muted-foreground">Saving update policy…</p>}
        {formError?.form === 'policy' && <div id="update-policy-error" role="alert" className="grid gap-2 text-sm text-destructive"><p>{formError.message}</p><Button type="button" variant="secondary" size="sm" className="justify-self-start" disabled={busy} onClick={() => savePolicy()}>Try again</Button></div>}
      </form> : <div className="grid gap-3 text-sm">
        <p>Update policy: {policies.find(item => item.id === policy)?.name}</p>
        {supports('automatic') && policy !== 'automatic' && <Button className="justify-self-start" variant="secondary" disabled={busy} onClick={() => void act({ action: 'automatic' })}>Use automatic updates</Button>}
      </div>}
    </>}
  </section>;
}
