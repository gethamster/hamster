import { useEffect, useRef, useState, type ReactNode } from 'react';
import { Button } from './components/ui/button';
import { Switch } from './components/ui/switch';
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from './components/ui/table';
import { PanelContentHeader } from './components/PanelContentHeader';
import { PillPicker } from './components/PillPicker';
import { ProjectSettings, type ProjectSettingsProps } from './components/ProjectSettings';
import { SettingsNote, SettingsRow, SettingsSection } from './components/SettingsSection';
import { DividedList } from './components/DividedList';
import { StatusRegion } from './components/StatusRegion';
import { LoadingPulse } from './components/LoadingPulse';
import { loadDeliverySettings, saveDeliverySettings, type DeliveryChange, type DeliverySettings as Settings } from './delivery-settings';
import { userMessage } from './api-errors.mjs';
import { runAction } from './run-action';

const hourly = (usd: number) => `$${usd.toFixed(2)} an hour`;

/** What each offered size costs an hour, without and with Docker, on a billed installation. */
function Prices({ prices, label }: { prices: NonNullable<Settings['prices']>; label: (size: string) => string }) {
  const notes = [
    !prices.charging && 'Sandbox time is not charged yet. These are the prices it will be charged at.',
    !prices.pricesCurrent && 'Current prices are unavailable, so these are the last known prices.',
  ].filter(Boolean).join(' ');
  return <SettingsSection label="Prices" description="Each minute a delivery sandbox runs is charged from your credits at its size’s price.">
    <div className="overflow-x-auto rounded-lg border">
      <Table>
        <TableHeader><TableRow>
          <TableHead>Size</TableHead>
          <TableHead className="text-right">Without Docker</TableHead>
          <TableHead className="text-right">With Docker</TableHead>
        </TableRow></TableHeader>
        <TableBody>{prices.sizes.map(row => <TableRow key={row.size}>
          <TableCell>{label(row.size)}</TableCell>
          <TableCell className="text-right whitespace-nowrap tabular-nums">{hourly(row.withoutDockerUsdHour)}</TableCell>
          <TableCell className="text-right whitespace-nowrap tabular-nums">{hourly(row.withDockerUsdHour)}</TableCell>
        </TableRow>)}</TableBody>
      </Table>
    </div>
    {notes && <SettingsNote>{notes}</SettingsNote>}
  </SettingsSection>;
}

/** Previews section in Settings > Delivery: shown only when the installation offers a preview service. */
export function PreviewLinksSection({
  projectId,
  previews,
  busy,
  onToggle,
}: {
  projectId: string;
  previews?: Settings['previewLinks'] | null;
  busy: boolean;
  onToggle: (enabled: boolean) => void;
}) {
  if (!previews?.offered) return null;
  return <SettingsSection label="Previews">
    <DividedList as="div" card>
      <SettingsRow label="Send a preview link" controlLayout="inline" htmlFor={`preview-links-control-${projectId}`}
        description="The delivery agent starts the app it changed and sends a link to try it."
        control={<Switch id={`preview-links-control-${projectId}`} checked={previews.enabled} disabled={busy}
          onCheckedChange={onToggle} />} />
    </DividedList>
  </SettingsSection>;
}

/** Settings > Delivery: the project's Docker setting, sandbox sizes and preview links. */
export function DeliverySettings({ tabs, ...props }: ProjectSettingsProps & { tabs?: ReactNode }) {
  return <ProjectSettings {...props} title="Delivery" empty="No project available" showHeader={false}>
    {projectId => <Delivery orgId={props.orgId} projectId={projectId} tabs={tabs} />}
  </ProjectSettings>;
}

function Delivery({ orgId, projectId, tabs }: { orgId: string; projectId: string; tabs?: ReactNode }) {
  const [settings, setSettings] = useState<Settings | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const mounted = useRef(true);
  async function load(signal?: AbortSignal) {
    const data = await loadDeliverySettings(orgId, projectId, signal);
    if (mounted.current && !signal?.aborted) setSettings(data);
  }
  useEffect(() => {
    mounted.current = true;
    const controller = new AbortController();
    load(controller.signal).catch(failure => { if (!controller.signal.aborted) setError(userMessage(failure)); });
    return () => { mounted.current = false; controller.abort(); };
  }, [orgId, projectId]);

  async function save(change: DeliveryChange, message: string) {
    if (busy) return;
    setBusy(true); setError(''); setNotice('');
    try {
      const outcome = await runAction(async () => {
        const saved = await saveDeliverySettings(orgId, projectId, change);
        if (mounted.current) setSettings(saved);
      }, { toastId: 'settings:delivery', onUncertain: said => { if (mounted.current) setError(said); } });
      if (outcome === 'ok' && mounted.current) setNotice(message);
    } finally { if (mounted.current) setBusy(false); }
  }

  const header = <PanelContentHeader title="Delivery" tabs={tabs} />;
  if (!settings) return <div className="grid gap-6">
    {header}
    {error ? <div className="grid gap-2"><p role="alert" className="text-sm text-destructive">{error}</p>
      <Button variant="secondary" size="sm" className="justify-self-start" onClick={() => { setError(''); void load().catch(failure => setError(userMessage(failure))); }}>Try again</Button></div>
      : <LoadingPulse label="Loading…" />}
  </div>;

  const docker = settings.dockerModes.find(mode => mode.value === settings.docker);
  const sizeName = (value: string) => settings.sizes.find(size => size.value === value);
  const sizeOptions = settings.sizes.map(size => ({ value: size.value, label: size.label, description: size.shape }));
  const rank = (value: string) => settings.sizes.findIndex(size => size.value === value);
  const start = sizeName(settings.size);
  const previews = settings.previewLinks;
  return <div className="grid gap-6" aria-busy={busy}>
    {header}
    <StatusRegion className={notice ? 'text-sm' : 'sr-only'}>{notice}</StatusRegion>
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    <SettingsSection label="Delivery sandboxes" description={settings.applies}>
      <DividedList as="div" card>
        <SettingsRow label="Docker" description={docker?.description}
          control={<PillPicker variant="field" ariaLabel="Docker" value={settings.docker} disabled={busy}
            options={settings.dockerModes.map(mode => ({ value: mode.value, label: mode.label, description: mode.description }))}
            onChange={value => { void save({ docker: value as Settings['docker'] }, 'Docker setting saved.'); }} />} />
        {settings.chooseSize ? <>
          <SettingsRow label="Default size" description="The size each new delivery sandbox starts at."
            control={<PillPicker variant="field" ariaLabel="Default size" value={settings.size} disabled={busy} options={sizeOptions}
              onChange={value => {
                // A larger default lifts the largest size with it, so the pair stays valid.
                const change: DeliveryChange = rank(value) > rank(settings.largestSize) ? { size: value as Settings['size'], largestSize: value as Settings['size'] } : { size: value as Settings['size'] };
                void save(change, 'Default size saved.');
              }} />} />
          <SettingsRow label="Largest size" description="A sandbox that runs out of memory moves up one size at a time, never above this one."
            control={<PillPicker variant="field" ariaLabel="Largest size" value={settings.largestSize} disabled={busy}
              options={sizeOptions.filter(option => rank(option.value) >= rank(settings.size))}
              onChange={value => { void save({ largestSize: value as Settings['largestSize'] }, 'Largest size saved.'); }} />} />
        </> : <SettingsRow label="Sandbox size" description={`${start?.label ?? 'Standard'} (${start?.shape ?? '4 vCPU, 8 GiB'}). This installation offers one size.`} />}
      </DividedList>
      {!settings.billed && <SettingsNote>Sandbox time is not billed on this installation.</SettingsNote>}
    </SettingsSection>
    {settings.prices && <Prices prices={settings.prices} label={value => sizeName(value)?.label ?? value} />}
    <PreviewLinksSection
      projectId={projectId}
      previews={previews}
      busy={busy}
      onToggle={enabled => { void save({ previewLinks: enabled }, 'Preview link setting saved.'); }}
    />
  </div>;
}
