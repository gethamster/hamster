import { useEffect, useState } from 'react';
import { request } from './api';
import { isAccessRefusal, userMessage } from './api-errors.mjs';
import { ConfirmInline } from './components/ConfirmInline';
import { DetailRow } from './components/DetailRow';
import { DividedList } from './components/DividedList';
import { SettingsSection, SettingsStatus } from './components/SettingsSection';
import { Button } from './components/ui/button';
import { runAction } from './run-action';

type Runner = {
  id: string;
  label: string;
  platform: string;
  state: 'active' | 'revoked';
  online: boolean;
  lastSeen: string | null;
  revokedAt: string | null;
  capabilities: string[] | null;
  slots: number;
  freeSlots: number;
  freeCpu: number;
  freeMemoryBytes: number;
  freeDiskBytes: number;
};

const endpoint = '/api/v1/build-runners';
const gib = (bytes: number) => (bytes / 1024 ** 3).toFixed(1);
const date = (time: string) => new Date(time).toLocaleString();

function status(row: Runner) {
  if (row.state === 'revoked') return row.revokedAt ? `Revoked on ${date(row.revokedAt)}` : 'Revoked';
  if (!row.lastSeen) return 'Waiting for the first connection';
  const state = row.online ? (row.freeSlots ? 'Online' : 'Busy') : 'Offline';
  return `${state} · Last seen ${date(row.lastSeen)}`;
}

export function RunnerHealth() {
  const [rows, setRows] = useState<Runner[]>();
  const [error, setError] = useState('');
  const [selected, setSelected] = useState<string>();
  const [uncertain, setUncertain] = useState('');
  const [busy, setBusy] = useState(false);
  const [retry, setRetry] = useState(0);

  useEffect(() => {
    if (busy) return;
    const controller = new AbortController();
    const { signal } = controller;
    let timer: number;
    async function load() {
      try {
        const result = await request<{ runners: Runner[] }>(endpoint, { signal });
        if (signal.aborted) return;
        setRows(result.runners);
        setError('');
        setUncertain('');
        setSelected(id => result.runners.some(r => r.id === id && r.state === 'active') ? id : undefined);
      } catch (failure) {
        if (signal.aborted) return;
        setError(userMessage(failure));
        if (isAccessRefusal(failure)) {
          setRows(undefined);
          setSelected(undefined);
          return;
        }
      }
      timer = window.setTimeout(load, 30000);
    }
    void load();
    return () => { controller.abort(); window.clearTimeout(timer); };
  }, [busy, retry]);

  async function revoke(row: Runner) {
    setBusy(true);
    setUncertain('');
    try {
      const result = await runAction(() => request(`${endpoint}/${row.id}/revoke`, { method: 'POST' }), {
        toastId: 'runner-revoke', onUncertain: setUncertain,
        describe: failure => {
          if (isAccessRefusal(failure)) {
            setError(userMessage(failure));
            setRows(undefined);
            setSelected(undefined);
            return null;
          }
          return userMessage(failure);
        },
      });
      if (result === 'ok') {
        setSelected(undefined);
        setRows(current => current?.map(r => r.id === row.id ? { ...r, state: 'revoked', online: false } : r));
      }
    } finally {
      setBusy(false);
    }
  }

  return <SettingsSection label="Registered Macs">
    {!rows && (error ? <div role="alert" className="flex flex-wrap items-center gap-2 text-sm text-destructive">
      {error}<Button variant="secondary" size="sm" onClick={() => setRetry(n => n + 1)}>Try again</Button>
    </div> : <SettingsStatus label="Loading Macs…" />)}
    {rows?.length === 0 && <SettingsStatus label="No Macs registered" />}
    {rows && rows.length > 0 && <DividedList card>{rows.map(row =>
      <DetailRow key={row.id} title={row.label} meta={status(row)}
        actions={row.state === 'active' && <Button variant="secondary" size="sm" disabled={busy}
          aria-expanded={selected === row.id} onClick={() => { setSelected(row.id); setUncertain(''); }}>Revoke</Button>}
        panel={selected === row.id && <>
          <ConfirmInline label={`Revoke access for ${row.label}`} busy={busy}
            message={`Revoke access for ${row.label}? This stops its builds. Register the Mac again to restore access.`}
            confirmLabel="Revoke access" onConfirm={() => void revoke(row)} onCancel={() => { setSelected(undefined); setUncertain(''); }} />
          {uncertain && <p role="alert" className="text-sm text-destructive">{uncertain}</p>}
        </>}>
        <div className="grid gap-1 text-xs text-muted-foreground">
          <p>{[row.platform, ...(row.capabilities ?? [])].join(' · ')}</p>
          {row.online && <p>{row.slots === 1 ? (row.freeSlots ? '1 slot free' : '1 slot in use') : `${row.freeSlots} of ${row.slots} slots free`} · {row.freeCpu.toFixed(1)} CPU cores, {gib(row.freeMemoryBytes)} GiB memory and {gib(row.freeDiskBytes)} GiB disk free</p>}
        </div>
      </DetailRow>
    )}</DividedList>}
  </SettingsSection>;
}
