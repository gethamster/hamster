import { useEffect, useState } from "react";
import { Plug } from "lucide-react";
import { isTransientError, post, request } from "../api";
import { DetailRow } from "../components/DetailRow";
import { ConfirmInline } from "../components/ConfirmInline";
import { DividedList } from "../components/DividedList";
import { Button } from "../components/ui/button";

type Connection = { id: string; label: string; credentialOwnerId: string; state: string; verified: boolean; challengeUrl: string };
function owningChallenge(value: Connection): string | undefined {
  try {
    const url = new URL(value.challengeUrl, window.location.origin);
    if (url.origin !== window.location.origin || url.pathname !== `/api/v1/outbound-connections/${value.id}/challenge` || url.search || url.hash || url.username || url.password) return;
    return url.href;
  } catch { return; }
}
export function ConnectionRequests({ conversationId, active }: { conversationId?: string; active: boolean }) {
  const [connections, setConnections] = useState<Connection[]>([]);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState<string>();
  const [revoking, setRevoking] = useState<string | null>(null);
  useEffect(() => {
    setConnections([]); setError("");
    if (!active || !conversationId) return;
    const abort = new AbortController();
    // A list slower than the poll interval is not requested again until it answers.
    let pending = false;
    const load = async () => {
      if (pending) return;
      pending = true;
      try {
        const value = await request<{ requests: Connection[] }>(`/api/v1/conversations/${encodeURIComponent(conversationId)}/outbound-connections`, { signal: abort.signal });
        if (!abort.signal.aborted) { setConnections(value.requests.filter(item => owningChallenge(item))); setError(""); }
      } catch (cause) {
        // A failed poll keeps the last good list. Transient failures retry quietly on the next poll; others are shown.
        if (!abort.signal.aborted && !isTransientError(cause)) setError((cause as Error).message);
      } finally { pending = false; }
    };
    void load(); const timer = window.setInterval(() => { if (!document.hidden) void load(); }, 3000);
    return () => { abort.abort(); window.clearInterval(timer); };
  }, [conversationId, active]);
  const revoke = async (connection: Connection) => {
    if (busy) return;
    setBusy(connection.id); setError("");
    const key = `studio:outbound:${connection.credentialOwnerId}:${connection.id}:revoke`;
    try {
      let operationId = sessionStorage.getItem(key);
      if (!operationId) { operationId = crypto.randomUUID(); sessionStorage.setItem(key, operationId); }
      await post(`/api/v1/outbound-connections/${encodeURIComponent(connection.id)}/challenge`, { operationId, decision: "revoke" });
      setConnections(values => values.filter(value => value.id !== connection.id)); setRevoking(null);
      sessionStorage.removeItem(key);
    } catch (cause) { setError((cause as Error).message); }
    finally { setBusy(undefined); }
  };
  if (!connections.length && !error) return null;
  return <DividedList aria-label="Connection requests">
    {connections.map(connection => <DetailRow key={connection.id} icon={<Plug size={17} />} title={connection.label}
      actions={connection.verified ? <Button size="sm" disabled={!!busy} aria-expanded={revoking === connection.id} onClick={() => setRevoking(revoking === connection.id ? null : connection.id)}>Revoke</Button> : <Button size="sm" nativeButton={false} render={<a href={owningChallenge(connection)} target="_blank" rel="noopener noreferrer" />}>Connect {connection.label}</Button>}
      panel={connection.verified && revoking === connection.id && <ConfirmInline label={`Revoke ${connection.label}`} message={`Revoke ${connection.label}? You cannot undo this.`} confirmLabel="Revoke" busy={busy === connection.id}
        onConfirm={() => void revoke(connection)} onCancel={() => setRevoking(null)} />} />)}
    {error && <li><p role="alert">{error}</p></li>}
  </DividedList>;
}
