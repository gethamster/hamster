import { useId, useState } from "react";
import { request } from "./api";
import { userMessage } from "./api-errors.mjs";
import { Button } from "./components/ui/button";
import { Input } from "./components/ui/input";
import { SignalTime } from "./SignalList";
import { useSignalRead } from "./signals-requests";
import type { SignalRecord } from "./signals-types";

type ErrorMute = {
  issue_id: string;
  reason: string;
  muted_by_name?: string;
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

  async function change(incidentId: string, days?: number, reason?: string) {
    if (pending) return false;
    setPending(true);
    setError("");
    try {
      const value = await request<ErrorMuteState>(path, {
        method: days === undefined ? "DELETE" : "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ incidentId, days, reason }),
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

  return { data, pending, error, clearError: () => setError(""), change };
}

export function IncidentErrorMute({ base, incident }: { base: string; incident: SignalRecord }) {
  const { data, pending, error, clearError, change } = useErrorMutes(base);
  const [choosing, setChoosing] = useState(false);
  const [days, setDays] = useState(7);
  const [reason, setReason] = useState("");
  const reasonId = useId();
  const mute = data?.items?.find(item => item.issue_id === incident.issue_id);
  const incidentId = incident.id;
  if (!data?.supported || !incidentId || (!mute && !data.canManage)) return null;

  return <div className="grid justify-items-start gap-2">
    {mute ? <>
      <span>Muted until <SignalTime value={mute.muted_until} /></span>
      <span className="break-words text-sm text-muted-foreground">{mute.reason}{mute.muted_by_name && ` · ${mute.muted_by_name}`}</span>
      {data.canManage && <Button variant="outline" disabled={pending} onClick={() => void change(incidentId)}>Unmute</Button>}
    </> : choosing ? <form className="signal-close-form" onSubmit={async event => {
      event.preventDefault();
      if (await change(incidentId, days, reason.trim())) setChoosing(false);
    }}>
      <label htmlFor={reasonId}>Reason</label>
      <Input id={reasonId} autoFocus required maxLength={1024} value={reason} onChange={event => setReason(event.target.value)} />
      <div className="flex flex-wrap gap-2" role="group" aria-label="Mute duration">
        {[1, 7, 30].map(duration => <Button key={duration} type="button" variant={days === duration ? "secondary" : "outline"}
          aria-pressed={days === duration} disabled={pending} onClick={() => setDays(duration)}>
          {duration === 1 ? "1 day" : `${duration} days`}
        </Button>)}
      </div>
      <p className="text-sm text-muted-foreground">Failing routes can still open incidents.</p>
      <div className="flex flex-wrap gap-2">
        <Button type="submit" disabled={pending || !reason.trim()}>Mute</Button>
        <Button type="button" variant="ghost" disabled={pending} onClick={() => { setChoosing(false); clearError(); }}>Cancel</Button>
      </div>
    </form> : <Button variant="outline" onClick={() => { setDays(7); setReason(""); setChoosing(true); }}>Mute this error</Button>}
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
  </div>;
}
