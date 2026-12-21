import { useState } from "react";
import { request } from "./api";
import { userMessage } from "./api-errors.mjs";
import { Button } from "./components/ui/button";
import { SignalTime } from "./SignalList";
import { useSignalRead } from "./signals-requests";
import type { SignalRecord } from "./signals-types";

type ErrorMute = {
  incident_id: string;
  scope: string;
  service: string;
  affected_id: string;
  error_type: string;
  muted_until: string;
};
type ErrorMuteState = { supported: boolean; canManage?: boolean; items?: ErrorMute[] };

function useErrorMutes(base: string) {
  const path = `${base}/error-mutes`;
  const read = useSignalRead<ErrorMuteState>(path, 10000);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState("");
  const [changed, setChanged] = useState<{ before: ErrorMuteState | null; value: ErrorMuteState } | null>(null);
  const data = changed && changed.before === read.data ? changed.value : read.data;

  async function change(incidentId: string, days?: number) {
    if (pending) return false;
    setPending(true);
    setError("");
    try {
      const value = await request<ErrorMuteState>(path, {
        method: days === undefined ? "DELETE" : "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ incidentId, days }),
      });
      setChanged({ before: read.data, value });
      read.refresh();
      return true;
    } catch (failure) {
      setError(userMessage(failure));
      return false;
    } finally {
      setPending(false);
    }
  }

  return { data, pending, error, change };
}

function MutedUntil({ mute }: { mute: ErrorMute }) {
  return <span>Muted until <SignalTime value={mute.muted_until} /></span>;
}

export function IncidentErrorMute({ base, incident }: { base: string; incident: SignalRecord }) {
  const { data, pending, error, change } = useErrorMutes(base);
  const [choosing, setChoosing] = useState(false);
  const [days, setDays] = useState(7);
  const mute = data?.items?.find(item => item.scope === incident.scope && item.service === incident.service && item.affected_id === incident.affected_id);
  const incidentId = incident.id;
  if (!data?.supported || !incidentId || (!mute && !data.canManage)) return null;

  return <div className="grid justify-items-start gap-2">
    {mute ? <div className="flex flex-wrap items-center gap-2">
      <MutedUntil mute={mute} />
      {data.canManage && <Button variant="outline" disabled={pending} onClick={() => void change(incidentId)}>End mute</Button>}
    </div> : choosing ? <div className="grid gap-2">
      <p className="text-sm text-muted-foreground">Failing routes can still open incidents.</p>
      <div className="flex flex-wrap gap-2" role="group" aria-label="Mute duration">
        {[1, 7, 30].map(duration => <Button key={duration} variant={days === duration ? "secondary" : "outline"}
          aria-pressed={days === duration} disabled={pending} onClick={() => setDays(duration)}>
          {duration === 1 ? "1 day" : `${duration} days`}
        </Button>)}
      </div>
      <div className="flex flex-wrap gap-2">
        <Button disabled={pending} onClick={async () => { if (await change(incidentId, days)) setChoosing(false); }}>Mute this error</Button>
        <Button variant="ghost" disabled={pending} onClick={() => { setChoosing(false); setDays(7); }}>Cancel</Button>
      </div>
    </div> : <Button variant="outline" onClick={() => { setDays(7); setChoosing(true); }}>Mute this error</Button>}
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
  </div>;
}

export function TelemetryErrorMutes({ base }: { base: string }) {
  const { data, pending, error, change } = useErrorMutes(base);
  if (!data?.supported) return null;
  return <section className="grid min-w-0 gap-2" aria-labelledby="telemetry-muted-errors">
    <h2 id="telemetry-muted-errors" className="text-sm font-medium">Muted errors</h2>
    {data.items?.length ? <ul className="divide-y rounded-lg border">
      {data.items.map(mute => <li key={mute.incident_id} className="flex flex-wrap items-center justify-between gap-2 p-3">
        <div className="grid min-w-0 gap-1 text-sm">
          <span className="break-all font-medium">{[mute.service, mute.error_type].filter(Boolean).join(" · ")}</span>
          <MutedUntil mute={mute} />
        </div>
        {data.canManage && <Button size="sm" variant="outline" disabled={pending} onClick={() => void change(mute.incident_id)}>End mute</Button>}
      </li>)}
    </ul> : <p className="text-sm text-muted-foreground">No muted errors.</p>}
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
  </section>;
}
